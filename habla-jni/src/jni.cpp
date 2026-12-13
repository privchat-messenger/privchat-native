// PrivChat — JNI del texto a voz, para es.secureaudit.p2pmsg.traduccion.HablaNativa
// (nucleo/jvmMain: Android y escritorio). Solo traduce nombres: la lógica está
// en sherpa.cpp, sapi.cpp o apple.mm, según la plataforma.
//
// El texto cruza como bytes UTF-8, no como String de JNI (el «UTF-8 modificado»
// de GetStringUTFChars rompe lo que no cabe en 3 bytes).
#include <jni.h>

#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "privchat_habla.h"

namespace {

void anotarTexto(JNIEnv *env, jobjectArray donde, const char *que) {
  if (!donde || env->GetArrayLength(donde) < 1) return;
  std::string limpio;
  for (const char *p = que; *p && limpio.size() < 200; ++p) limpio.push_back((*p >= 32 && *p < 127) ? *p : '?');
  jstring s = env->NewStringUTF(limpio.c_str());
  if (s) env->SetObjectArrayElement(donde, 0, s);
}

// Códigos y nombres nuestros: ASCII corto.
std::string corto(JNIEnv *env, jstring s, size_t tope) {
  std::string r;
  if (!s) return r;
  const char *c = env->GetStringUTFChars(s, nullptr);
  if (c) {
    size_t n = std::strlen(c);
    r.assign(c, n > tope ? tope : n);
    env->ReleaseStringUTFChars(s, c);
  }
  return r;
}

}  // namespace

#define JNI_FN(tipo, nombre) JNIEXPORT tipo JNICALL Java_es_secureaudit_p2pmsg_traduccion_HablaNativa_##nombre

extern "C" {

JNI_FN(jboolean, nativeConPaquete)(JNIEnv *, jclass) { return pc_habla_con_paquete() ? JNI_TRUE : JNI_FALSE; }

JNI_FN(jboolean, nativeAdmite)(JNIEnv *env, jclass, jstring idioma) {
  std::string i = corto(env, idioma, 8);
  return pc_habla_admite(i.c_str()) ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jboolean, nativePoner)(JNIEnv *env, jclass, jstring nombre, jbyteArray datos) {
  if (!nombre || !datos) return JNI_FALSE;
  std::string n = corto(env, nombre, 64);
  jsize largo = env->GetArrayLength(datos);
  // Sección crítica: sin copia intermedia; pc_habla_poner solo copia.
  void *p = env->GetPrimitiveArrayCritical(datos, nullptr);
  if (!p) return JNI_FALSE;
  int r = pc_habla_poner(n.c_str(), static_cast<const uint8_t *>(p), static_cast<size_t>(largo));
  env->ReleasePrimitiveArrayCritical(datos, p, JNI_ABORT);
  return r ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jlong, nativeCargar)(JNIEnv *env, jclass, jint hilos, jobjectArray error) {
  char err[256] = "";
  jlong id = pc_habla_cargar(hilos, err, sizeof err);
  if (!id) anotarTexto(env, error, err);
  return id;
}

// frecuencia[0] recibe los Hz. El texto se COPIA antes de sintetizar: la
// síntesis dura segundos.
JNI_FN(jfloatArray, nativeSintetizar)(JNIEnv *env, jclass, jlong id, jbyteArray texto, jstring idioma,
                                      jintArray frecuencia, jobjectArray error) {
  char err[256] = "";
  if (!texto || !frecuencia || env->GetArrayLength(frecuencia) < 1) {
    anotarTexto(env, error, "argumentos");
    return nullptr;
  }
  jsize n = env->GetArrayLength(texto);
  std::string t;
  try {
    t.resize(static_cast<size_t>(n));
  } catch (...) {
    anotarTexto(env, error, "sin memoria");
    return nullptr;
  }
  if (n > 0) env->GetByteArrayRegion(texto, 0, n, reinterpret_cast<jbyte *>(&t[0]));
  // Un 0 en medio cortaría el texto en C: fuera.
  for (char &c : t) if (c == 0) c = ' ';
  std::string i = corto(env, idioma, 8);
  int32_t muestras = 0, hz = 0;
  float *pcm = pc_habla_sintetizar(id, t.c_str(), i.c_str(), &muestras, &hz, err, sizeof err);
  if (!pcm) {
    anotarTexto(env, error, err);
    return nullptr;
  }
  jfloatArray sal = env->NewFloatArray(muestras);
  if (sal) {
    env->SetFloatArrayRegion(sal, 0, muestras, pcm);
    jint f = hz;
    env->SetIntArrayRegion(frecuencia, 0, 1, &f);
  }
  pc_habla_liberar(pcm);
  return sal;
}

JNI_FN(void, nativeCancelar)(JNIEnv *, jclass) { pc_habla_cancelar(); }

JNI_FN(jint, nativeSoltar)(JNIEnv *, jclass, jlong id) { return pc_habla_soltar(id); }

}  // extern "C"
