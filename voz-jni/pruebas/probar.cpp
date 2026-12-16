// Prueba de la API C sin JVM: probar <modelo.bin> <detector.bin> <audio.wav> [idioma] [hilos]
// El WAV tiene que ser PCM de 16 bits, mono, 16 kHz (el de los audios de la F0).
#include <algorithm>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <fstream>
#include <iterator>
#include <string>
#include <vector>

#include "privchat_voz.h"

static std::vector<uint8_t> leer(const char *ruta) {
  std::ifstream f(ruta, std::ios::binary);
  return std::vector<uint8_t>((std::istreambuf_iterator<char>(f)), std::istreambuf_iterator<char>());
}

int main(int argc, char **argv) {
  if (argc < 4) {
    std::fprintf(stderr, "uso: probar modelo detector audio.wav [idioma|auto] [hilos] [rapido]\n");
    return 2;
  }
  const char *idioma = (argc > 4 && std::strcmp(argv[4], "auto") != 0) ? argv[4] : nullptr;
  int hilos = argc > 5 ? std::atoi(argv[5]) : 4;
  auto m = leer(argv[1]), d = leer(argv[2]), w = leer(argv[3]);
  // Busca los trozos «fmt » y «data» del WAV (PCM de 16 bits o coma flotante de 32).
  size_t pos = 12, ini = 0, largo = 0;
  uint16_t formato = 1;
  while (pos + 8 <= w.size()) {
    uint32_t n;
    std::memcpy(&n, &w[pos + 4], 4);
    if (!std::memcmp(&w[pos], "fmt ", 4)) std::memcpy(&formato, &w[pos + 8], 2);
    if (!std::memcmp(&w[pos], "data", 4)) {
      ini = pos + 8;
      largo = std::min<size_t>(n, w.size() - ini);
      break;
    }
    pos += 8 + n + (n & 1);
  }
  if (!largo) {
    std::fprintf(stderr, "WAV sin datos\n");
    return 2;
  }
  std::vector<float> pcm;
  if (formato == 3) {
    pcm.resize(largo / 4);
    std::memcpy(pcm.data(), &w[ini], pcm.size() * 4);
  } else {
    pcm.resize(largo / 2);
    for (size_t i = 0; i < pcm.size(); ++i) {
      int16_t s;
      std::memcpy(&s, &w[ini + 2 * i], 2);
      pcm[i] = s / 32768.0f;
    }
  }
  char err[256] = "";
  auto t0 = std::chrono::steady_clock::now();
  int64_t id = pc_voz_cargar(m.data(), m.size(), d.data(), d.size(), err, sizeof err);
  auto t1 = std::chrono::steady_clock::now();
  if (!id) {
    std::fprintf(stderr, "cargar: %s\n", err);
    return 1;
  }
  char lengua[16] = "";
  // Sexto argumento «rapido»: el modo de los subtítulos de llamada.
  bool rapido = argc > 6 && std::strcmp(argv[6], "rapido") == 0;
  char *t = (rapido ? pc_voz_transcribir_rapido : pc_voz_transcribir)(id, pcm.data(), pcm.size(), idioma, hilos, lengua, sizeof lengua, err, sizeof err);
  auto t2 = std::chrono::steady_clock::now();
  double seg = pcm.size() / 16000.0;
  double carga = std::chrono::duration<double>(t1 - t0).count(), trans = std::chrono::duration<double>(t2 - t1).count();
  if (!t) {
    std::fprintf(stderr, "transcribir: %s\n", err);
    return 1;
  }
  std::printf("audio_s=%.2f carga_s=%.2f transcribir_s=%.2f rtf=%.3f idioma=%s\ntexto=[%s]\n", seg, carga, trans,
              trans / seg, lengua, t);
  pc_voz_liberar(t);
  int s1 = pc_voz_soltar(id), c = pc_voz_cargados(), s2 = pc_voz_soltar(id);
  std::printf("soltar=%d cargados=%d viejo=%d\n", s1, c, s2);
  return 0;
}
