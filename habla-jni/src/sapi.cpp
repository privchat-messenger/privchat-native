// PrivChat — texto a voz con las voces instaladas de Windows (SAPI 5 y
// OneCore), para «Escuchar la traducción» (docs/diseno-traduccion-chats.md
// §4.3). El audio se escribe en un flujo EN MEMORIA (22 050 Hz, 16 bits,
// mono): ni fichero ni altavoz. SAPI no abre conexiones al sintetizar (medido
// sin red en la F0); las voces de otro idioma las instala la persona desde
// Configuración, nunca la app.
#include <windows.h>

#include <objbase.h>
#include <sapi.h>

#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>
#include <vector>

#include "privchat_habla.h"

namespace {

const int FRECUENCIA = 22050;
// OneCore primero: son las voces de los paquetes de idioma de Windows 10/11.
const wchar_t *const CATEGORIAS[] = {
    L"HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Speech_OneCore\\Voices",
    L"HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Speech\\Voices",
};

std::mutex g_turno;
std::atomic<bool> g_cancelar{false};
std::atomic<bool> g_en_curso{false};

void anotar(char *err, size_t n, const char *que) {
  if (err && n) std::snprintf(err, n, "%s", que);
}

struct Com {
  bool mio;
  Com() { mio = SUCCEEDED(CoInitializeEx(nullptr, COINIT_MULTITHREADED)); }
  ~Com() {
    if (mio) CoUninitialize();
  }
};

template <typename T>
struct Soltar {
  T *p = nullptr;
  ~Soltar() {
    if (p) p->Release();
  }
};

// El idioma primario de Windows (LANGID & 0x3ff) de cada uno de los nuestros.
int primario(const char *idioma) {
  static const struct { const char *i; int p; } TABLA[] = {
      {"ar", 0x01}, {"zh", 0x04}, {"de", 0x07}, {"en", 0x09}, {"es", 0x0A}, {"fr", 0x0C}, {"it", 0x10},
      {"pt", 0x16}, {"ru", 0x19}, {"tr", 0x1F}, {"uk", 0x22}, {"fa", 0x29},
  };
  if (!idioma) return 0;
  for (const auto &t : TABLA) if (std::strcmp(t.i, idioma) == 0) return t.p;
  return 0;
}

// Las voces instaladas de ese idioma, las de la región del usuario delante.
// Quien llama las suelta.
std::vector<ISpObjectToken *> voces(int prim) {
  std::vector<ISpObjectToken *> delante, detras;
  LANGID mia = LANGIDFROMLCID(GetUserDefaultLCID());
  for (const wchar_t *categoria : CATEGORIAS) {
    Soltar<ISpObjectTokenCategory> cat;
    if (FAILED(CoCreateInstance(CLSID_SpObjectTokenCategory, nullptr, CLSCTX_ALL, IID_ISpObjectTokenCategory,
                                reinterpret_cast<void **>(&cat.p))))
      continue;
    if (FAILED(cat.p->SetId(categoria, FALSE))) continue;
    Soltar<IEnumSpObjectTokens> lista;
    if (FAILED(cat.p->EnumTokens(nullptr, nullptr, &lista.p)) || !lista.p) continue;
    ULONG cuantas = 0;
    if (FAILED(lista.p->GetCount(&cuantas))) continue;
    for (ULONG i = 0; i < cuantas && i < 256; ++i) {
      ISpObjectToken *voz = nullptr;
      if (FAILED(lista.p->Item(i, &voz)) || !voz) continue;
      bool vale = false, regional = false;
      Soltar<ISpDataKey> atributos;
      if (SUCCEEDED(voz->OpenKey(L"Attributes", &atributos.p)) && atributos.p) {
        LPWSTR lenguas = nullptr;
        if (SUCCEEDED(atributos.p->GetStringValue(L"Language", &lenguas)) && lenguas) {
          // «40A» o «C0A;40A»: LCID en hexadecimal.
          for (const wchar_t *p = lenguas; *p;) {
            wchar_t *fin = nullptr;
            unsigned long lcid = std::wcstoul(p, &fin, 16);
            if (fin == p) break;
            if (static_cast<int>(lcid & 0x3ff) == prim) {
              vale = true;
              if (static_cast<LANGID>(lcid) == mia) regional = true;
            }
            p = fin;
            while (*p == L';' || *p == L' ') ++p;
          }
          CoTaskMemFree(lenguas);
        }
      }
      if (!vale) voz->Release();
      else if (regional) delante.push_back(voz);
      else detras.push_back(voz);
    }
  }
  delante.insert(delante.end(), detras.begin(), detras.end());
  return delante;
}

void soltarVoces(std::vector<ISpObjectToken *> &v) {
  for (auto *t : v) t->Release();
  v.clear();
}

// Sintetiza con UNA voz. 1 = hecho, 0 = esta voz no pudo, -1 = cancelado.
int conVoz(ISpObjectToken *voz, const std::wstring &texto, std::vector<float> &sal) {
  Soltar<ISpVoice> v;
  if (FAILED(CoCreateInstance(CLSID_SpVoice, nullptr, CLSCTX_ALL, IID_ISpVoice, reinterpret_cast<void **>(&v.p)))) return 0;
  if (FAILED(v.p->SetVoice(voz))) return 0;
  Soltar<IStream> memoria;
  if (FAILED(CreateStreamOnHGlobal(nullptr, TRUE, &memoria.p))) return 0;
  Soltar<ISpStream> flujo;
  if (FAILED(CoCreateInstance(CLSID_SpStream, nullptr, CLSCTX_ALL, IID_ISpStream, reinterpret_cast<void **>(&flujo.p)))) return 0;
  WAVEFORMATEX f = {};
  f.wFormatTag = WAVE_FORMAT_PCM;
  f.nChannels = 1;
  f.nSamplesPerSec = FRECUENCIA;
  f.wBitsPerSample = 16;
  f.nBlockAlign = 2;
  f.nAvgBytesPerSec = FRECUENCIA * 2;
  if (FAILED(flujo.p->SetBaseStream(memoria.p, SPDFID_WaveFormatEx, &f))) return 0;
  // FALSE: el formato es el nuestro; si la voz da otro, SAPI lo convierte.
  if (FAILED(v.p->SetOutput(flujo.p, FALSE))) return 0;
  // SPF_IS_NOT_XML: un «<» del texto es un «<», no una orden.
  if (FAILED(v.p->Speak(texto.c_str(), SPF_ASYNC | SPF_IS_NOT_XML, nullptr))) return 0;
  for (;;) {
    HRESULT h = v.p->WaitUntilDone(50);
    if (h == S_OK) break;
    if (FAILED(h)) return 0;
    if (g_cancelar.load()) {
      v.p->Speak(nullptr, SPF_PURGEBEFORESPEAK, nullptr);
      return -1;
    }
  }
  STATSTG datos = {};
  if (FAILED(memoria.p->Stat(&datos, STATFLAG_NONAME))) return 0;
  HGLOBAL h = nullptr;
  if (FAILED(GetHGlobalFromStream(memoria.p, &h)) || !h) return 0;
  size_t bytes = static_cast<size_t>(datos.cbSize.QuadPart);
  if (bytes < 2 || bytes > GlobalSize(h)) return 0;
  const short *p = static_cast<const short *>(GlobalLock(h));
  if (!p) return 0;
  size_t n = bytes / 2;
  sal.resize(n);
  for (size_t i = 0; i < n; ++i) sal[i] = p[i] / 32768.0f;
  GlobalUnlock(h);
  return n > 0 ? 1 : 0;
}

}  // namespace

extern "C" {

int pc_habla_con_paquete(void) { return 0; }

int pc_habla_admite(const char *idioma) {
  int prim = primario(idioma);
  if (!prim) return 0;
  Com com;
  auto v = voces(prim);
  int hay = v.empty() ? 0 : 1;
  soltarVoces(v);
  return hay;
}

int pc_habla_poner(const char *, const uint8_t *, size_t) { return 0; }

int64_t pc_habla_cargar(int, char *, size_t) { return 1; }

float *pc_habla_sintetizar(int64_t id, const char *texto, const char *idioma, int32_t *n_muestras, int32_t *frecuencia,
                           char *err, size_t n_err) {
  if (id != 1 || !texto || !n_muestras || !frecuencia) {
    anotar(err, n_err, "argumentos");
    return nullptr;
  }
  int prim = primario(idioma);
  if (!prim) {
    anotar(err, n_err, "idioma");
    return nullptr;
  }
  int largo = MultiByteToWideChar(CP_UTF8, 0, texto, -1, nullptr, 0);
  if (largo <= 1) {
    anotar(err, n_err, "texto");
    return nullptr;
  }
  std::wstring ancho(static_cast<size_t>(largo), L'\0');
  MultiByteToWideChar(CP_UTF8, 0, texto, -1, &ancho[0], largo);
  ancho.resize(static_cast<size_t>(largo) - 1);

  std::lock_guard<std::mutex> turno(g_turno);
  g_cancelar.store(false);
  g_en_curso.store(true);
  Com com;
  auto candidatas = voces(prim);
  std::vector<float> pcm;
  int r = 0;
  for (auto *voz : candidatas) {
    pcm.clear();
    r = conVoz(voz, ancho, pcm);
    if (r != 0) break;
  }
  bool habia = !candidatas.empty();
  soltarVoces(candidatas);
  g_en_curso.store(false);
  if (r == -1) {
    anotar(err, n_err, "cancelado");
    return nullptr;
  }
  if (r != 1 || pcm.empty() || pcm.size() > 0x7fffffffu) {
    anotar(err, n_err, habia ? "sintesis" : "sin voz");
    return nullptr;
  }
  float *sal = static_cast<float *>(std::malloc(pcm.size() * sizeof(float)));
  if (!sal) {
    anotar(err, n_err, "sin memoria");
    return nullptr;
  }
  std::memcpy(sal, pcm.data(), pcm.size() * sizeof(float));
  *n_muestras = static_cast<int32_t>(pcm.size());
  *frecuencia = FRECUENCIA;
  return sal;
}

void pc_habla_liberar(float *pcm) { std::free(pcm); }

void pc_habla_cancelar(void) {
  if (g_en_curso.load()) g_cancelar.store(true);
}

int pc_habla_soltar(int64_t id) { return id == 1 ? 1 : 0; }

}  // extern "C"
