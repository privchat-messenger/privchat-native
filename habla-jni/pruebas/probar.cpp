// Prueba de `privchat_habla` sin JVM:
//
//   probar_habla <idioma> <texto UTF-8> [salida.pcm] [carpeta del modelo]
//
// Dice si hay voz para el idioma, sintetiza y escribe cuánto audio salió y
// cuánto tardó. Con [salida.pcm] deja el PCM (float32 LE, mono) para oírlo o
// pasárselo a Whisper: eso lo hace ESTA prueba, no la biblioteca. Con paquete
// (Linux), la carpeta del modelo trae los ficheros de sherpa-onnx tal cual.
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "privchat_habla.h"

static bool poner(const std::string &carpeta, const char *fichero, const char *nombre) {
  std::string ruta = carpeta + "/" + fichero;
  FILE *f = std::fopen(ruta.c_str(), "rb");
  if (!f) { std::printf("falta %s\n", ruta.c_str()); return false; }
  std::vector<unsigned char> b;
  unsigned char tmp[65536];
  size_t n;
  while ((n = std::fread(tmp, 1, sizeof tmp, f)) > 0) b.insert(b.end(), tmp, tmp + n);
  std::fclose(f);
  return pc_habla_poner(nombre, b.data(), b.size()) == 1;
}

int main(int argc, char **argv) {
  if (argc < 3) { std::printf("uso: probar_habla <idioma> <texto> [salida.pcm] [carpeta del modelo]\n"); return 2; }
  const char *idioma = argv[1];
  std::printf("con_paquete=%d admite(%s)=%d\n", pc_habla_con_paquete(), idioma, pc_habla_admite(idioma));
  for (const char *i : {"en", "es", "ru", "zh", "fr", "de", "pt", "ar", "uk", "tr", "fa", "it"})
    std::printf("%s=%d ", i, pc_habla_admite(i));
  std::printf("\n");
  char err[256] = "";
  auto t0 = std::chrono::steady_clock::now();
  if (pc_habla_con_paquete()) {
    if (argc < 5) { std::printf("falta la carpeta del modelo\n"); return 2; }
    std::string c = argv[4];
    if (!poner(c, "tts.json", "habla.json") || !poner(c, "unicode_indexer.bin", "habla.indice") ||
        !poner(c, "voice.bin", "habla.estilo") || !poner(c, "duration_predictor.int8.onnx", "habla.duracion") ||
        !poner(c, "text_encoder.int8.onnx", "habla.texto") || !poner(c, "vector_estimator.int8.onnx", "habla.vector") ||
        !poner(c, "vocoder.int8.onnx", "habla.vocoder")) { std::printf("no se pudo poner el modelo\n"); return 1; }
  }
  long long id = pc_habla_cargar(4, err, sizeof err);
  auto t1 = std::chrono::steady_clock::now();
  if (!id) { std::printf("cargar: %s\n", err); return 1; }
  std::printf("cargar_ms=%lld\n", (long long)std::chrono::duration_cast<std::chrono::milliseconds>(t1 - t0).count());
  for (int vuelta = 0; vuelta < 2; ++vuelta) {
    int n = 0, hz = 0;
    auto a = std::chrono::steady_clock::now();
    float *pcm = pc_habla_sintetizar(id, argv[2], idioma, &n, &hz, err, sizeof err);
    auto b = std::chrono::steady_clock::now();
    if (!pcm) { std::printf("sintetizar: %s\n", err); return 1; }
    double pico = 0, suma = 0;
    for (int i = 0; i < n; ++i) { double v = std::fabs(pcm[i]); if (v > pico) pico = v; suma += v * v; }
    std::printf("vuelta %d: %d muestras a %d Hz = %.2f s; pico %.3f; rms %.4f; sintetizar_ms=%lld\n", vuelta, n, hz,
                hz ? (double)n / hz : 0.0, pico, n ? std::sqrt(suma / n) : 0.0,
                (long long)std::chrono::duration_cast<std::chrono::milliseconds>(b - a).count());
    if (vuelta == 0 && argc >= 4 && std::strlen(argv[3]) > 0) {
      FILE *f = std::fopen(argv[3], "wb");
      if (f) { std::fwrite(pcm, sizeof(float), n, f); std::fclose(f); }
    }
    pc_habla_liberar(pcm);
  }
  std::printf("soltar=%d\n", pc_habla_soltar(id));
  return 0;
}
