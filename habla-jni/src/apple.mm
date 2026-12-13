// PrivChat — texto a voz con las voces del sistema de macOS
// (AVSpeechSynthesizer), para «Escuchar la traducción»
// (docs/diseno-traduccion-chats.md §4.3). El audio se recoge en memoria con
// write:toBufferCallback: — ni fichero ni altavoz. Medido en la F0 con la red
// negada al proceso: sintetiza igual. Las voces «mejoradas» las baja la
// persona en Ajustes del Sistema; la app no puede ni lo intenta.
#import <AVFoundation/AVFoundation.h>
#import <Foundation/Foundation.h>

#include <unistd.h>

#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <mutex>
#include <vector>

#include "privchat_habla.h"

namespace {

std::mutex g_turno;
std::atomic<bool> g_cancelar{false};
std::atomic<bool> g_en_curso{false};

void anotar(char *err, size_t n, const char *que) {
  if (err && n) std::snprintf(err, n, "%s", que);
}

bool idiomaValido(const char *idioma) {
  if (!idioma) return false;
  size_t n = std::strlen(idioma);
  if (n < 2 || n > 3) return false;
  for (size_t i = 0; i < n; ++i) if (idioma[i] < 'a' || idioma[i] > 'z') return false;
  return true;
}

// La voz instalada para ese idioma: la de la región del usuario si la hay, y
// de entre las que valgan, la de mejor calidad.
AVSpeechSynthesisVoice *vozDe(const char *idioma) {
  NSString *pref = [NSString stringWithUTF8String:idioma];
  NSString *conGuion = [pref stringByAppendingString:@"-"];
  NSString *region = [[NSLocale currentLocale] objectForKey:NSLocaleCountryCode];
  NSString *mia = region ? [NSString stringWithFormat:@"%@-%@", pref, region] : nil;
  AVSpeechSynthesisVoice *mejor = nil;
  NSInteger nota = -1;
  for (AVSpeechSynthesisVoice *v in [AVSpeechSynthesisVoice speechVoices]) {
    NSString *l = v.language;
    if (!([l isEqualToString:pref] || [l hasPrefix:conGuion])) continue;
    NSInteger n = (NSInteger)v.quality * 2 + ((mia && [l isEqualToString:mia]) ? 1 : 0);
    if (n > nota) {
      nota = n;
      mejor = v;
    }
  }
  return mejor;
}

}  // namespace

extern "C" {

int pc_habla_con_paquete(void) { return 0; }

int pc_habla_admite(const char *idioma) {
  if (!idiomaValido(idioma)) return 0;
  @autoreleasepool {
    return vozDe(idioma) ? 1 : 0;
  }
}

int pc_habla_poner(const char *, const uint8_t *, size_t) { return 0; }

int64_t pc_habla_cargar(int, char *, size_t) { return 1; }

float *pc_habla_sintetizar(int64_t id, const char *texto, const char *idioma, int32_t *n_muestras, int32_t *frecuencia,
                           char *err, size_t n_err) {
  if (id != 1 || !texto || !*texto || !n_muestras || !frecuencia || !idiomaValido(idioma)) {
    anotar(err, n_err, "argumentos");
    return nullptr;
  }
  std::lock_guard<std::mutex> turno(g_turno);
  g_cancelar.store(false);
  g_en_curso.store(true);
  // Lo que comparte el bloque: vive hasta que el bloque se suelta.
  struct Recogido {
    std::mutex m;
    std::vector<float> pcm;
    double hz = 0;
    bool fin = false;
  };
  auto recogido = std::make_shared<Recogido>();
  bool cancelado = false, sinVoz = false, sinTexto = false;
  @autoreleasepool {
    NSString *t = [NSString stringWithUTF8String:texto];
    AVSpeechSynthesisVoice *voz = vozDe(idioma);
    if (!t) sinTexto = true;
    else if (!voz) sinVoz = true;
    else {
      AVSpeechSynthesizer *s = [[AVSpeechSynthesizer alloc] init];
      AVSpeechUtterance *u = [AVSpeechUtterance speechUtteranceWithString:t];
      u.voice = voz;
      [s writeUtterance:u
       toBufferCallback:^(AVAudioBuffer *b) {
         if (![b isKindOfClass:[AVAudioPCMBuffer class]]) return;
         AVAudioPCMBuffer *pcm = (AVAudioPCMBuffer *)b;
         std::lock_guard<std::mutex> g(recogido->m);
         AVAudioFrameCount n = pcm.frameLength;
         if (n == 0) {
           recogido->fin = true;
           return;
         }
         recogido->hz = pcm.format.sampleRate;
         size_t antes = recogido->pcm.size();
         recogido->pcm.resize(antes + n);
         // El primer canal: las voces del sistema son mono.
         if (pcm.floatChannelData) {
           std::memcpy(&recogido->pcm[antes], pcm.floatChannelData[0], n * sizeof(float));
         } else if (pcm.int16ChannelData) {
           const int16_t *p = pcm.int16ChannelData[0];
           for (AVAudioFrameCount i = 0; i < n; ++i) recogido->pcm[antes + i] = p[i] / 32768.0f;
         } else if (pcm.int32ChannelData) {
           const int32_t *p = pcm.int32ChannelData[0];
           for (AVAudioFrameCount i = 0; i < n; ++i) recogido->pcm[antes + i] = p[i] / 2147483648.0f;
         } else {
           recogido->pcm.resize(antes);
         }
       }];
      // Los búferes llegan por el bucle de eventos: se le da vueltas al de este
      // hilo (y el principal de la app ya gira solo). Tope: 90 s.
      NSDate *limite = [NSDate dateWithTimeIntervalSinceNow:90];
      for (;;) {
        {
          std::lock_guard<std::mutex> g(recogido->m);
          if (recogido->fin) break;
        }
        if (g_cancelar.load() || [limite timeIntervalSinceNow] < 0) {
          [s stopSpeakingAtBoundary:AVSpeechBoundaryImmediate];
          cancelado = true;
          break;
        }
        // Sin fuentes en este hilo vuelve en el acto: que no gire en vacío.
        if (CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, true) == kCFRunLoopRunFinished) usleep(20000);
      }
    }
  }
  g_en_curso.store(false);
  if (sinTexto || sinVoz) {
    anotar(err, n_err, sinVoz ? "sin voz" : "texto");
    return nullptr;
  }
  if (cancelado) {
    anotar(err, n_err, g_cancelar.load() ? "cancelado" : "plazo");
    return nullptr;
  }
  std::lock_guard<std::mutex> g(recogido->m);
  if (recogido->pcm.empty() || recogido->hz <= 0 || recogido->pcm.size() > 0x7fffffffu) {
    anotar(err, n_err, "sintesis");
    return nullptr;
  }
  float *sal = static_cast<float *>(std::malloc(recogido->pcm.size() * sizeof(float)));
  if (!sal) {
    anotar(err, n_err, "sin memoria");
    return nullptr;
  }
  std::memcpy(sal, recogido->pcm.data(), recogido->pcm.size() * sizeof(float));
  *n_muestras = static_cast<int32_t>(recogido->pcm.size());
  *frecuencia = static_cast<int32_t>(recogido->hz + 0.5);
  return sal;
}

void pc_habla_liberar(float *pcm) { std::free(pcm); }

void pc_habla_cancelar(void) {
  if (g_en_curso.load()) g_cancelar.store(true);
}

int pc_habla_soltar(int64_t id) { return id == 1 ? 1 : 0; }

}  // extern "C"
