// PrivChat — envoltura C de whisper.cpp. Ver privchat_voz.h.
#include "privchat_voz.h"

#include <algorithm>
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <map>
#include <mutex>
#include <string>
#include <vector>

#include "whisper.h"

#if defined(_MSC_VER) && (defined(_M_X64) || defined(_M_IX86))
#include <immintrin.h>
#include <intrin.h>
#elif defined(__x86_64__)
#include <cpuid.h>
#endif

namespace {

// Topes de la frontera: nada de fuera manda más que esto.
const size_t TOPE_MODELO = 256u << 20;        // small q5_1 son 190 MB
const size_t TOPE_DETECTOR = 4u << 20;        // Silero son 0,9 MB
const size_t FREC = 16000;
const size_t MIN_MUESTRAS = FREC / 2;         // menos de medio segundo no se mira
const size_t TOPE_MUESTRAS = FREC * 60 * 15;  // 15 min: ninguna nota de PrivChat llega
const size_t MIN_VOZ = FREC * 3 / 10;         // menos de 0,3 s de voz = no hay voz
// Medido el 06-12-2026 (diseño §14.8): con 0,1 s de margen el detector se comía
// los bordes de las frases (inglés: 25,8 % de error en trozos cortos, 16 % sin
// recortar); sin recortar nada, Whisper inventa texto en los silencios largos.
const size_t MARGEN = FREC / 2;               // 0,5 s a cada lado de cada tramo
const size_t HUECO = FREC * 3;                // una pausa de hasta 3 s entre dos tramos se deja entera
// Contexto de audio del modo rápido: 768 de 1500 (15,36 s de los 30 de Whisper).
// La mitad de tiempo por trozo y 1–2 puntos más de error; por debajo de 640 el
// error se dispara (§14.8).
const size_t MIN_BLOQUE = FREC * 2;            // un bloque de menos de 2 s no se separa del siguiente
const size_t TOPE_BLOQUES = 16;               // más silencios largos que esto: lo demás va junto
const int CTX_RAPIDO = 768;
const size_t TOPE_RAPIDO = FREC * 15;         // más largo que esto no cabe en ese contexto: modo normal
const int TOPE_CARGADOS = 1;                  // presupuesto de memoria (diseño §12)

struct Cargado {
  whisper_context *ctx = nullptr;
  whisper_vad_context *vad = nullptr;
};

std::mutex cerrojo;
// En el montón y sin destructor al salir del proceso, como en traductor-jni:
// la memoria la recoge el sistema; pc_voz_soltar la libera en vida.
std::map<int64_t, Cargado> &cargados() {
  static auto *m = new std::map<int64_t, Cargado>();
  return *m;
}
int64_t siguiente = 1;

void anotar(char *err, size_t n, const char *que) {
  if (err && n) std::snprintf(err, n, "%s", que);
}

void callar(ggml_log_level, const char *, void *) {}

// Lector de un bloque de memoria para whisper_model_loader.
struct Bloque {
  const uint8_t *p;
  size_t n;
  size_t pos;
};
size_t bloque_leer(void *ctx, void *salida, size_t cuanto) {
  auto *b = static_cast<Bloque *>(ctx);
  size_t queda = b->n - b->pos;
  size_t c = std::min(cuanto, queda);
  if (c) std::memcpy(salida, b->p + b->pos, c);
  b->pos += c;
  return c;
}
bool bloque_fin(void *ctx) {
  auto *b = static_cast<Bloque *>(ctx);
  return b->pos >= b->n;
}
void bloque_cerrar(void *) {}

// Una sola transcripción a la vez (la guarda el cerrojo): su avance y su
// cancelación son del proceso, y se leen y piden desde otros hilos.
std::atomic<int> avance_actual{0};
std::atomic<bool> en_curso{false};
std::atomic<bool> cancelado{false};

bool abortar(void *) { return cancelado.load(); }

std::atomic<int> bloque_actual{0};
std::atomic<int> bloques_total{1};

void progreso(whisper_context *, whisper_state *, int p, void *) {
  // El detector se lleva el primer 5 %; el resto se reparte entre los bloques.
  int n = std::max(1, bloques_total.load());
  int hecho = bloque_actual.load() * 100 + std::max(0, std::min(100, p));
  avance_actual.store(5 + hecho * 95 / (n * 100));
}

struct EnCurso {
  EnCurso() {
    cancelado.store(false);
    avance_actual.store(0);
    en_curso.store(true);
  }
  ~EnCurso() {
    en_curso.store(false);
    avance_actual.store(0);
  }
};

// En x86-64 ggml va compilado con AVX2, FMA, F16C y BMI2 (sin ellos Whisper
// tarda más que el propio audio: medido, 1,2–1,9 veces). Un procesador que no
// los tenga moriría con SIGILL: se mira antes de cargar y se dice que no.
bool cpu_vale() {
#if defined(__x86_64__) || defined(_M_X64)
#if defined(_MSC_VER)
  int r[4];
  __cpuid(r, 0);
  if (r[0] < 7) return false;
  __cpuid(r, 1);
  const bool osxsave = r[2] & (1 << 27), avx = r[2] & (1 << 28), fma = r[2] & (1 << 12), f16c = r[2] & (1 << 29);
  if (!(osxsave && avx && fma && f16c)) return false;
  if ((_xgetbv(0) & 6) != 6) return false;
  __cpuidex(r, 7, 0);
  return (r[1] & (1 << 5)) && (r[1] & (1 << 8));
#else
  unsigned a = 0, b = 0, c = 0, d = 0;
  if (!__get_cpuid(1, &a, &b, &c, &d)) return false;
  const bool osxsave = c & (1u << 27), avx = c & (1u << 28), fma = c & (1u << 12), f16c = c & (1u << 29);
  if (!(osxsave && avx && fma && f16c)) return false;
  unsigned lo = 0, hi = 0;
  __asm__ __volatile__("xgetbv" : "=a"(lo), "=d"(hi) : "c"(0));
  if ((lo & 6) != 6) return false;
  if (!__get_cpuid_count(7, 0, &a, &b, &c, &d)) return false;
  return (b & (1u << 5)) && (b & (1u << 8));
#endif
#else
  return true;
#endif
}

bool idioma_valido(const char *s) {
  if (!s) return false;
  size_t n = std::strlen(s);
  if (n < 2 || n > 3) return false;
  for (size_t i = 0; i < n; ++i)
    if (s[i] < 'a' || s[i] > 'z') return false;
  return whisper_lang_id(s) >= 0;
}

}  // namespace

extern "C" {

int64_t pc_voz_cargar(const uint8_t *modelo, size_t n_modelo, const uint8_t *detector, size_t n_detector, char *err,
                      size_t n_err) {
  if (!modelo || !detector || n_modelo < 1024 || n_detector < 1024) {
    anotar(err, n_err, "argumentos");
    return 0;
  }
  if (n_modelo > TOPE_MODELO || n_detector > TOPE_DETECTOR) {
    anotar(err, n_err, "demasiado grande");
    return 0;
  }
  if (!cpu_vale()) {
    anotar(err, n_err, "procesador sin AVX2");
    return 0;
  }
  std::lock_guard<std::mutex> g(cerrojo);
  if (static_cast<int>(cargados().size()) >= TOPE_CARGADOS) {
    anotar(err, n_err, "ya hay un modelo cargado");
    return 0;
  }
  whisper_log_set(callar, nullptr);
  Cargado c;
  try {
    whisper_context_params cp = whisper_context_default_params();
    cp.use_gpu = false;
    cp.flash_attn = false;
    Bloque bm{modelo, n_modelo, 0};
    whisper_model_loader lm{&bm, bloque_leer, bloque_fin, bloque_cerrar};
    c.ctx = whisper_init_with_params(&lm, cp);
    if (!c.ctx) {
      anotar(err, n_err, "el modelo no se pudo cargar");
      return 0;
    }
    whisper_vad_context_params vp = whisper_vad_default_context_params();
    vp.use_gpu = false;
    vp.n_threads = 1;
    Bloque bd{detector, n_detector, 0};
    whisper_model_loader ld{&bd, bloque_leer, bloque_fin, bloque_cerrar};
    c.vad = whisper_vad_init_with_params(&ld, vp);
    if (!c.vad) {
      whisper_free(c.ctx);
      anotar(err, n_err, "el detector de voz no se pudo cargar");
      return 0;
    }
  } catch (...) {
    if (c.vad) whisper_vad_free(c.vad);
    if (c.ctx) whisper_free(c.ctx);
    anotar(err, n_err, "excepcion al cargar");
    return 0;
  }
  int64_t id = siguiente++;
  cargados()[id] = c;
  return id;
}

namespace {
char *transcribir(int64_t id, const float *pcm, size_t n_muestras, const char *idioma, int hilos, bool rapido,
                  char *idioma_sal, size_t n_idioma_sal, char *err, size_t n_err) {
  if (idioma_sal && n_idioma_sal) idioma_sal[0] = 0;
  if (!pcm || n_muestras > TOPE_MUESTRAS) {
    anotar(err, n_err, "argumentos");
    return nullptr;
  }
  if (idioma && !idioma_valido(idioma)) {
    anotar(err, n_err, "idioma desconocido");
    return nullptr;
  }
  hilos = std::max(1, std::min(8, hilos));
  std::lock_guard<std::mutex> g(cerrojo);
  auto it = cargados().find(id);
  if (it == cargados().end()) {
    anotar(err, n_err, "identificador desconocido");
    return nullptr;
  }
  Cargado &c = it->second;
  auto vacio = []() {
    char *s = static_cast<char *>(std::malloc(1));
    if (s) s[0] = 0;
    return s;
  };
  if (n_muestras < MIN_MUESTRAS) return vacio();
  try {
    EnCurso marca;

    // 1. El detector de voz: solo se transcribe lo que es voz.
    whisper_vad_params vp = whisper_vad_default_params();
    whisper_vad_segments *tramos = whisper_vad_segments_from_samples(c.vad, vp, pcm, static_cast<int>(n_muestras));
    if (!tramos) {
      anotar(err, n_err, "el detector de voz fallo");
      return nullptr;
    }
    // Bloques: lo que va seguido se transcribe junto; un silencio de más de
    // HUECO abre bloque nuevo (cada uno, su pasada de Whisper: así una frase
    // tras un silencio largo no se pierde ni se pega a la anterior).
    std::vector<std::vector<float>> bloques;
    size_t hasta = 0;  // para no repetir muestras si dos tramos con margen se pisan
    size_t solo_voz = 0;
    int n = whisper_vad_segments_n_segments(tramos);
    for (int i = 0; i < n; ++i) {
      // Centésimas de segundo sobre el audio original.
      double t0 = whisper_vad_segments_get_segment_t0(tramos, i) / 100.0;
      double t1 = whisper_vad_segments_get_segment_t1(tramos, i) / 100.0;
      if (!(t1 > t0)) continue;
      size_t a = static_cast<size_t>(std::max(0.0, t0) * FREC);
      size_t b = std::min(n_muestras, static_cast<size_t>(t1 * FREC));
      if (b <= a) continue;
      solo_voz += b - a;
      a = a > MARGEN ? a - MARGEN : 0;
      b = std::min(n_muestras, b + MARGEN);
      bool nuevo = bloques.empty();
      if (!nuevo && a > hasta) {
        if (a - hasta <= HUECO) {
          a = hasta;  // una pausa corta se deja como está: quitarla pega las frases
        } else if (bloques.back().size() >= MIN_BLOQUE && bloques.size() < TOPE_BLOQUES) {
          nuevo = true;
        }
      }
      a = std::max(a, hasta);
      if (b <= a) continue;
      if (nuevo) bloques.emplace_back();
      bloques.back().insert(bloques.back().end(), pcm + a, pcm + b);
      hasta = b;
    }
    whisper_vad_free_segments(tramos);
    if (solo_voz < MIN_VOZ || bloques.empty()) return vacio();
    avance_actual.store(5);
    if (cancelado.load()) {
      anotar(err, n_err, "cancelado");
      return nullptr;
    }

    // 2. Whisper, con las opciones con las que se midió en la F0 (las de
    // whisper-cli): haz de 5, sin marcas de tiempo, sin contexto previo.
    std::string texto;
    std::string lengua = idioma ? idioma : "";
    bloques_total.store(static_cast<int>(bloques.size()));
    for (size_t k = 0; k < bloques.size(); ++k) {
      const std::vector<float> &voz = bloques[k];
      bloque_actual.store(static_cast<int>(k));
      whisper_full_params p = whisper_full_default_params(WHISPER_SAMPLING_BEAM_SEARCH);
      p.n_threads = hilos;
      p.translate = false;
      p.no_context = true;
      p.no_timestamps = true;
      p.print_special = false;
      p.print_progress = false;
      p.print_realtime = false;
      p.print_timestamps = false;
      p.suppress_blank = true;
      p.suppress_nst = true;
      // El idioma se detecta en el primer bloque y vale para los demás.
      p.language = lengua.empty() ? "auto" : lengua.c_str();
      p.detect_language = false;
      p.vad = false;  // ya está hecho arriba, sin ruta de fichero
      if (rapido && voz.size() <= TOPE_RAPIDO) p.audio_ctx = CTX_RAPIDO;
      p.progress_callback = progreso;
      p.progress_callback_user_data = nullptr;
      p.abort_callback = abortar;
      p.abort_callback_user_data = nullptr;
      int r = whisper_full(c.ctx, p, voz.data(), static_cast<int>(voz.size()));
      if (cancelado.load()) {
        anotar(err, n_err, "cancelado");
        return nullptr;
      }
      if (r != 0) {
        anotar(err, n_err, "whisper fallo");
        return nullptr;
      }
      std::string parte;
      int ns = whisper_full_n_segments(c.ctx);
      for (int i = 0; i < ns; ++i) {
        const char *s = whisper_full_get_segment_text(c.ctx, i);
        if (s) parte += s;
      }
      // Espacios de los bordes.
      size_t ini = parte.find_first_not_of(" \t\r\n");
      size_t fin = parte.find_last_not_of(" \t\r\n");
      if (ini != std::string::npos) {
        if (!texto.empty()) texto += ' ';
        texto += parte.substr(ini, fin - ini + 1);
      }
      if (lengua.empty()) {
        const char *l = whisper_lang_str(whisper_full_lang_id(c.ctx));
        if (l) lengua = l;
      }
    }
    if (idioma_sal && n_idioma_sal) std::snprintf(idioma_sal, n_idioma_sal, "%s", lengua.c_str());
    char *sal = static_cast<char *>(std::malloc(texto.size() + 1));
    if (!sal) {
      anotar(err, n_err, "sin memoria");
      return nullptr;
    }
    std::memcpy(sal, texto.c_str(), texto.size() + 1);
    return sal;
  } catch (...) {
    anotar(err, n_err, "excepcion al transcribir");
    return nullptr;
  }
}
}  // namespace

char *pc_voz_transcribir(int64_t id, const float *pcm, size_t n_muestras, const char *idioma, int hilos,
                         char *idioma_sal, size_t n_idioma_sal, char *err, size_t n_err) {
  return transcribir(id, pcm, n_muestras, idioma, hilos, false, idioma_sal, n_idioma_sal, err, n_err);
}

char *pc_voz_transcribir_rapido(int64_t id, const float *pcm, size_t n_muestras, const char *idioma, int hilos,
                                char *idioma_sal, size_t n_idioma_sal, char *err, size_t n_err) {
  return transcribir(id, pcm, n_muestras, idioma, hilos, true, idioma_sal, n_idioma_sal, err, n_err);
}

void pc_voz_liberar(char *texto) { std::free(texto); }

int pc_voz_soltar(int64_t id) {
  std::lock_guard<std::mutex> g(cerrojo);
  auto it = cargados().find(id);
  if (it == cargados().end()) return 0;
  if (it->second.vad) whisper_vad_free(it->second.vad);
  if (it->second.ctx) whisper_free(it->second.ctx);
  cargados().erase(it);
  return 1;
}

int pc_voz_avance(void) { return en_curso.load() ? avance_actual.load() : 0; }

void pc_voz_cancelar(void) {
  if (en_curso.load()) cancelado.store(true);
}

int pc_voz_cargados(void) {
  std::lock_guard<std::mutex> g(cerrojo);
  return static_cast<int>(cargados().size());
}

}  // extern "C"
