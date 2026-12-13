// PrivChat — JNI de la transcripción, para es.secureaudit.p2pmsg.traduccion.VozNativa
// (nucleo/jvmMain: Android y escritorio). Solo traduce nombres: toda la lógica
// está en voz.cpp, que es también lo que usa el iPhone por cinterop.
//
// El texto cruza como bytes UTF-8, no como String de JNI (el «UTF-8 modificado»
// de NewStringUTF rompe lo que no cabe en 3 bytes).
#include <jni.h>

#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "privchat_voz.h"

namespace {

void anotarTexto(JNIEnv *env, jobjectArray donde, const char *que) {
  if (!donde || env->GetArrayLength(donde) < 1) return;
  // Mensajes nuestros y códigos de idioma: ASCII.
  std::string limpio;
  for (const char *p = que; *p && limpio.size() < 200; ++p) limpio.push_back((*p >= 32 && *p < 127) ? *p : '?');
  jstring s = env->NewStringUTF(limpio.c_str());
  if (s) env->SetObjectArrayElement(donde, 0, s);
}

// Bytes de un byte[] sin copia mientras dure el objeto (sección crítica: nada
// de JNI ni de esperas entre medias; pc_voz_cargar solo lee y copia).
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

#define JNI_FN(tipo, nombre) JNIEXPORT tipo JNICALL Java_es_secureaudit_p2pmsg_traduccion_VozNativa_##nombre

extern "C" {

JNI_FN(jlong, nativeCargar)(JNIEnv *env, jclass, jbyteArray modelo, jbyteArray detector, jobjectArray error) {
  char err[256] = "";
  jlong id = 0;
  if (!modelo || !detector) {
    anotarTexto(env, error, "argumentos");
    return 0;
  }
  {
    Critico m(env, modelo), d(env, detector);
    if (!m.p || !d.p) {
      std::snprintf(err, sizeof err, "sin memoria");
    } else {
      id = pc_voz_cargar(m.datos(), m.largo(), d.datos(), d.largo(), err, sizeof err);
    }
  }
  if (!id) anotarTexto(env, error, err);
  return id;
}

// El PCM se COPIA (GetFloatArrayRegion): la transcripción dura segundos y una
// sección crítica tan larga pararía al recolector de la JVM.
static jbyteArray transcribirJni(JNIEnv *env, jlong id, jfloatArray pcm, jstring idioma, jint hilos,
                                 jobjectArray idiomaSal, jobjectArray error, bool rapido) {
  char err[256] = "";
  if (!pcm) {
    anotarTexto(env, error, "argumentos");
    return nullptr;
  }
  jsize n = env->GetArrayLength(pcm);
  std::vector<float> muestras;
  try {
    muestras.resize(static_cast<size_t>(n));
  } catch (...) {
    anotarTexto(env, error, "sin memoria");
    return nullptr;
  }
  if (n > 0) env->GetFloatArrayRegion(pcm, 0, n, muestras.data());
  std::string lengua;
  if (idioma) {
    const char *c = env->GetStringUTFChars(idioma, nullptr);
    if (c) {
      lengua.assign(c, std::strlen(c) > 8 ? 8 : std::strlen(c));
      env->ReleaseStringUTFChars(idioma, c);
    }
  }
  char detectado[16] = "";
  char *t = (rapido ? pc_voz_transcribir_rapido : pc_voz_transcribir)(
      id, muestras.data(), muestras.size(), idioma ? lengua.c_str() : nullptr, hilos, detectado, sizeof detectado, err,
      sizeof err);
  if (!t) {
    anotarTexto(env, error, err);
    return nullptr;
  }
  anotarTexto(env, idiomaSal, detectado);
  size_t largo = std::strlen(t);
  jbyteArray sal = env->NewByteArray(static_cast<jsize>(largo));
  if (sal) env->SetByteArrayRegion(sal, 0, static_cast<jsize>(largo), reinterpret_cast<const jbyte *>(t));
  pc_voz_liberar(t);
  return sal;
}

JNI_FN(jbyteArray, nativeTranscribir)(JNIEnv *env, jclass, jlong id, jfloatArray pcm, jstring idioma, jint hilos,
                                      jobjectArray idiomaSal, jobjectArray error) {
  return transcribirJni(env, id, pcm, idioma, hilos, idiomaSal, error, false);
}

JNI_FN(jbyteArray, nativeTranscribirRapido)(JNIEnv *env, jclass, jlong id, jfloatArray pcm, jstring idioma, jint hilos,
                                            jobjectArray idiomaSal, jobjectArray error) {
  return transcribirJni(env, id, pcm, idioma, hilos, idiomaSal, error, true);
}

JNI_FN(jint, nativeAvance)(JNIEnv *, jclass) { return pc_voz_avance(); }

JNI_FN(void, nativeCancelar)(JNIEnv *, jclass) { pc_voz_cancelar(); }

JNI_FN(jint, nativeSoltar)(JNIEnv *, jclass, jlong id) { return pc_voz_soltar(id); }

JNI_FN(jint, nativeCargados)(JNIEnv *, jclass) { return pc_voz_cargados(); }

}  // extern "C"
