// PrivChat — JNI de la traducción, para es.secureaudit.p2pmsg.traduccion.TraductorNativo
// (nucleo/jvmMain: Android y escritorio). Solo traduce nombres: toda la lógica
// está en traductor.cpp, que es también lo que usa el iPhone por cinterop.
//
// El texto cruza como bytes UTF-8, no como String de JNI: el «UTF-8 modificado»
// de NewStringUTF rompe los emojis (4 bytes) y un 0 dentro del texto.
#include <jni.h>

#include <cstdio>
#include <cstring>
#include <string>

#include "privchat_traductor.h"

namespace {

void anotarError(JNIEnv *env, jobjectArray error, const char *que) {
  if (!error || env->GetArrayLength(error) < 1) return;
  // Los mensajes de error son nuestros o de Marian: ASCII.
  std::string limpio;
  for (const char *p = que; *p && limpio.size() < 200; ++p) limpio.push_back((*p >= 32 && *p < 127) ? *p : '?');
  jstring s = env->NewStringUTF(limpio.c_str());
  if (s) env->SetObjectArrayElement(error, 0, s);
}

// Bytes de un byte[] sin copia mientras dure el objeto (sección crítica: nada
// de JNI ni de esperas entre medias; pc_trad_cargar solo copia y calcula).
struct Critico {
  JNIEnv *env;
  jbyteArray a;
  jbyte *p = nullptr;
  jsize n = 0;
  Critico(JNIEnv *e, jbyteArray arr) : env(e), a(arr) {
    if (a) {
      n = env->GetArrayLength(a);
      p = static_cast<jbyte *>(env->GetPrimitiveArrayCritical(a, nullptr));
    }
  }
  ~Critico() {
    if (p) env->ReleasePrimitiveArrayCritical(a, p, JNI_ABORT);
  }
  const uint8_t *datos() const { return reinterpret_cast<const uint8_t *>(p); }
  size_t largo() const { return p ? static_cast<size_t>(n) : 0; }
};

}  // namespace

#define JNI_FN(tipo, nombre) \
  JNIEXPORT tipo JNICALL Java_es_secureaudit_p2pmsg_traduccion_TraductorNativo_##nombre

extern "C" {

JNI_FN(jlong, nativeCargar)(JNIEnv *env, jclass, jbyteArray modelo, jbyteArray lista, jbyteArray vocabOrigen,
                            jbyteArray vocabDestino, jobjectArray error) {
  char err[256] = "";
  jlong id = 0;
  if (!modelo || !lista || !vocabOrigen) {
    anotarError(env, error, "argumentos");
    return 0;
  }
  {
    // Las copias a memoria alineada se hacen aquí dentro; la construcción del
    // modelo (lo lento) también, pero no toca la JVM. Son < 100 ms medidos.
    Critico m(env, modelo), l(env, lista), vo(env, vocabOrigen), vd(env, vocabDestino);
    if (!m.p || !l.p || !vo.p) {
      std::snprintf(err, sizeof err, "sin memoria");
    } else {
      id = pc_trad_cargar(m.datos(), m.largo(), l.datos(), l.largo(), vo.datos(), vo.largo(), vd.datos(),
                          vd.largo(), err, sizeof err);
    }
  }
  if (!id) anotarError(env, error, err);
  return id;
}

JNI_FN(jbyteArray, nativeTraducir)(JNIEnv *env, jclass, jlong id, jbyteArray textoUtf8, jobjectArray error) {
  char err[256] = "";
  if (!textoUtf8) {
    anotarError(env, error, "argumentos");
    return nullptr;
  }
  jsize n = env->GetArrayLength(textoUtf8);
  std::string texto(static_cast<size_t>(n), '\0');
  if (n > 0) env->GetByteArrayRegion(textoUtf8, 0, n, reinterpret_cast<jbyte *>(&texto[0]));
  if (std::memchr(texto.data(), 0, texto.size())) {
    anotarError(env, error, "texto con un cero dentro");
    return nullptr;
  }
  char *t = pc_trad_traducir(id, texto.c_str(), err, sizeof err);
  if (!t) {
    anotarError(env, error, err);
    return nullptr;
  }
  size_t largo = std::strlen(t);
  jbyteArray sal = env->NewByteArray(static_cast<jsize>(largo));
  if (sal) env->SetByteArrayRegion(sal, 0, static_cast<jsize>(largo), reinterpret_cast<const jbyte *>(t));
  pc_trad_liberar(t);
  return sal;
}

JNI_FN(jint, nativeSoltar)(JNIEnv *, jclass, jlong id) { return pc_trad_soltar(id); }

JNI_FN(jint, nativeCargados)(JNIEnv *, jclass) { return pc_trad_cargados(); }

}  // extern "C"
