// PrivChat — texto a voz con sherpa-onnx 2.0.3 (Apache-2.0) y Supertonic-3
// (pesos OpenRAIL-M), para Linux y Android
// (docs/diseno-traduccion-chats.md §4.3). Sin eSpeak ni nada GPL: Supertonic
// lee los caracteres tal cual.
//
// El modelo entra por memoria (pc_habla_poner → la tabla que parchear.py
// añade a sherpa-onnx) y el audio sale por memoria. Aquí no se abre ningún
// fichero ni ningún socket, y solo se usa la CPU.
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>

#include "privchat_habla.h"
#include "sherpa-onnx/c-api/c-api.h"

extern "C" int PrivChatMemPoner(const char *nombre, const char *datos, size_t n);
extern "C" void PrivChatMemVaciar(void);
extern "C" int PrivChatMemHay(const char *nombre);

namespace {

// Un fichero del paquete no pasa de esto (PaqueteIdioma.MAX_FICHERO).
const size_t MAX_FICHERO = 96u * 1024 * 1024;
const char *const NOMBRES[] = {"habla.json", "habla.indice", "habla.estilo", "habla.duracion",
                               "habla.texto", "habla.vector", "habla.vocoder"};
// Cómo se llama cada uno en la tabla en memoria: sherpa-onnx mira la extensión.
const char *const RUTAS[] = {"/pcmem/tts.json", "/pcmem/unicode_indexer.bin", "/pcmem/voice.bin",
                             "/pcmem/duration_predictor.onnx", "/pcmem/text_encoder.onnx",
                             "/pcmem/vector_estimator.onnx", "/pcmem/vocoder.onnx"};
// Los 31 idiomas de Supertonic-3.
const char *const IDIOMAS[] = {"en", "ko", "ja", "ar", "bg", "cs", "da", "de", "el", "es", "et", "fi", "fr", "hi", "hr", "hu",
                               "id", "it", "lt", "lv", "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "tr", "uk", "vi"};

std::mutex g_turno;
const SherpaOnnxOfflineTts *g_motor = nullptr;
int64_t g_id = 0;
int64_t g_siguiente = 1;
std::atomic<bool> g_cancelar{false};
std::atomic<bool> g_en_curso{false};

void anotar(char *err, size_t n, const char *que) {
  if (err && n) std::snprintf(err, n, "%s", que);
}

// La ruta en memoria de un fichero del paquete, o nullptr si el nombre no es de los nuestros.
const char *ruta(const char *nombre) {
  if (!nombre) return nullptr;
  for (int i = 0; i < 7; ++i) if (std::strcmp(NOMBRES[i], nombre) == 0) return RUTAS[i];
  return nullptr;
}

bool idiomaValido(const char *idioma) {
  if (!idioma) return false;
  for (const char *c : IDIOMAS) if (std::strcmp(c, idioma) == 0) return true;
  return false;
}

int32_t alAvanzar(const float *, int32_t, float, void *) { return g_cancelar.load() ? 0 : 1; }

}  // namespace

extern "C" {

int pc_habla_con_paquete(void) { return 1; }

int pc_habla_admite(const char *idioma) { return idiomaValido(idioma) ? 1 : 0; }

int pc_habla_poner(const char *nombre, const uint8_t *datos, size_t n) {
  const char *donde = ruta(nombre);
  if (!donde || !datos || n == 0 || n > MAX_FICHERO) return 0;
  return PrivChatMemPoner(donde, reinterpret_cast<const char *>(datos), n);
}

int64_t pc_habla_cargar(int hilos, char *err, size_t n_err) {
  std::lock_guard<std::mutex> turno(g_turno);
  if (g_motor) {
    PrivChatMemVaciar();
    anotar(err, n_err, "ya hay uno cargado");
    return 0;
  }
  const char *const *r = RUTAS;
  for (int i = 0; i < 7; ++i) {
    if (!PrivChatMemHay(r[i])) {
      PrivChatMemVaciar();
      anotar(err, n_err, "falta un fichero del modelo");
      return 0;
    }
  }
  SherpaOnnxOfflineTtsConfig c;
  std::memset(&c, 0, sizeof c);
  c.model.supertonic.tts_json = r[0];
  c.model.supertonic.unicode_indexer = r[1];
  c.model.supertonic.voice_style = r[2];
  c.model.supertonic.duration_predictor = r[3];
  c.model.supertonic.text_encoder = r[4];
  c.model.supertonic.vector_estimator = r[5];
  c.model.supertonic.vocoder = r[6];
  c.model.num_threads = hilos < 1 ? 1 : (hilos > 8 ? 8 : hilos);
  c.model.provider = "cpu";
  c.model.debug = 0;
  c.max_num_sentences = 1;
  c.silence_scale = 0.2f;
  const SherpaOnnxOfflineTts *m = nullptr;
  try {
    m = SherpaOnnxCreateOfflineTts(&c);
  } catch (...) {
    m = nullptr;
  }
  // Cargado o no, el modelo en claro no se queda en la tabla.
  PrivChatMemVaciar();
  if (!m) {
    anotar(err, n_err, "no se pudo montar el motor");
    return 0;
  }
  g_motor = m;
  g_id = g_siguiente++;
  return g_id;
}

float *pc_habla_sintetizar(int64_t id, const char *texto, const char *idioma, int32_t *n_muestras, int32_t *frecuencia,
                           char *err, size_t n_err) {
  if (!texto || !*texto || !n_muestras || !frecuencia) {
    anotar(err, n_err, "argumentos");
    return nullptr;
  }
  if (!idiomaValido(idioma)) {
    anotar(err, n_err, "idioma");
    return nullptr;
  }
  std::lock_guard<std::mutex> turno(g_turno);
  if (!g_motor || id != g_id) {
    anotar(err, n_err, "identificador");
    return nullptr;
  }
  g_cancelar.store(false);
  g_en_curso.store(true);
  SherpaOnnxGenerationConfig g;
  std::memset(&g, 0, sizeof g);
  g.silence_scale = 0.2f;
  g.speed = 1.0f;
  g.sid = 0;
  g.num_steps = 5;
  std::string extra = std::string("{\"lang\": \"") + idioma + "\"}";
  g.extra = extra.c_str();
  const SherpaOnnxGeneratedAudio *a = nullptr;
  try {
    a = SherpaOnnxOfflineTtsGenerateWithConfig(g_motor, texto, &g, alAvanzar, nullptr);
  } catch (...) {
    a = nullptr;
  }
  g_en_curso.store(false);
  if (g_cancelar.load()) {
    if (a) SherpaOnnxDestroyOfflineTtsGeneratedAudio(a);
    anotar(err, n_err, "cancelado");
    return nullptr;
  }
  if (!a || !a->samples || a->n <= 0 || a->sample_rate <= 0) {
    if (a) SherpaOnnxDestroyOfflineTtsGeneratedAudio(a);
    anotar(err, n_err, "sintesis");
    return nullptr;
  }
  float *sal = static_cast<float *>(std::malloc(static_cast<size_t>(a->n) * sizeof(float)));
  if (!sal) {
    SherpaOnnxDestroyOfflineTtsGeneratedAudio(a);
    anotar(err, n_err, "sin memoria");
    return nullptr;
  }
  std::memcpy(sal, a->samples, static_cast<size_t>(a->n) * sizeof(float));
  *n_muestras = a->n;
  *frecuencia = a->sample_rate;
  SherpaOnnxDestroyOfflineTtsGeneratedAudio(a);
  return sal;
}

void pc_habla_liberar(float *pcm) { std::free(pcm); }

void pc_habla_cancelar(void) {
  if (g_en_curso.load()) g_cancelar.store(true);
}

int pc_habla_soltar(int64_t id) {
  std::lock_guard<std::mutex> turno(g_turno);
  if (!g_motor || id != g_id) return 0;
  SherpaOnnxDestroyOfflineTts(g_motor);
  g_motor = nullptr;
  g_id = 0;
  return 1;
}

}  // extern "C"
