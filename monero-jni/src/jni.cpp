// La frontera JNI de privchat-monero, sobre la frontera C (privchat_monero.h).
// Clase Kotlin: es.secureaudit.p2pmsg.monero.MoneroNativo (nucleo/jvmMain),
// para Android y la JVM del escritorio.
//
// El transporte: cada monedero lleva una referencia global al objeto Kotlin
// `MoneroNativo.Transporte`. Lo llaman el hilo dueño del monedero y los hilos
// del grupo de E/S de wallet2 (refresh() pide los bloques en paralelo), que
// nacen en C++: cada llamada se engancha a la JVM y se suelta al volver. Nunca
// se deja un hilo enganchado para soltarlo al morir: los hilos del grupo
// mueren en los destructores estáticos, cuando la JVM ya se está cerrando, y
// soltarse entonces bloquea la salida para siempre (visto en la fase 1).
//
// Los secretos que vienen de Kotlin (contraseña, semilla) llegan en byte[]:
// se copian a un búfer propio, se usan y se ponen a ceros; el byte[] lo pone a
// ceros Kotlin. Los que salen (la semilla) salen en byte[], nunca en String.
#include <jni.h>

#include "../privchat_monero.h"

#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

namespace {

JavaVM *g_vm = nullptr;

// Engancha el hilo a la JVM mientras dura, si no lo estaba ya.
struct Enganche {
    JNIEnv *env = nullptr;
    bool mio = false;
    Enganche() {
        if (!g_vm) return;
        if (g_vm->GetEnv(reinterpret_cast<void **>(&env), JNI_VERSION_1_6) == JNI_OK) return;
        env = nullptr;
#ifdef __ANDROID__
        if (g_vm->AttachCurrentThreadAsDaemon(&env, nullptr) != JNI_OK) env = nullptr;
#else
        if (g_vm->AttachCurrentThreadAsDaemon(reinterpret_cast<void **>(&env), nullptr) != JNI_OK) env = nullptr;
#endif
        mio = env != nullptr;
    }
    ~Enganche() {
        if (mio) g_vm->DetachCurrentThread();
    }
};

void ceros(void *p, size_t n) {
    volatile unsigned char *v = static_cast<volatile unsigned char *>(p);
    while (n--) *v++ = 0;
}

// byte[] → búfer propio que se pone a ceros al salir.
struct Secreto {
    std::vector<uint8_t> b;
    Secreto(JNIEnv *env, jbyteArray a) {
        if (!a) return;
        const jsize n = env->GetArrayLength(a);
        b.resize(static_cast<size_t>(n));
        if (n) env->GetByteArrayRegion(a, 0, n, reinterpret_cast<jbyte *>(b.data()));
    }
    ~Secreto() { if (!b.empty()) ceros(b.data(), b.size()); }
    const uint8_t *datos() const { return b.empty() ? nullptr : b.data(); }
    size_t largo() const { return b.size(); }
};

struct Cadena {
    std::string s;
    Cadena(JNIEnv *env, jstring j) {
        if (!j) return;
        const char *c = env->GetStringUTFChars(j, nullptr);
        if (c) { s = c; env->ReleaseStringUTFChars(j, c); }
    }
};

// El contexto del transporte de un monedero.
struct Ctx {
    jobject transporte = nullptr;  // referencia global
    jmethodID peticion = nullptr;
};

int32_t transporteJni(void *ctx, const char *host, const char *puerto, const uint8_t *peticion, size_t largo,
                      uint32_t plazo_ms, int32_t para, pm_poner_fn poner, void *destino) {
    auto *c = static_cast<Ctx *>(ctx);
    Enganche enganche;
    JNIEnv *env = enganche.env;
    if (!env || !c || !c->transporte) return -1;
    if (env->PushLocalFrame(8) != 0) return -1;
    jstring jh = env->NewStringUTF(host);
    jstring jp = env->NewStringUTF(puerto);
    jbyteArray jr = env->NewByteArray(static_cast<jsize>(largo));
    if (jr) env->SetByteArrayRegion(jr, 0, static_cast<jsize>(largo), reinterpret_cast<const jbyte *>(peticion));
    jbyteArray resp = nullptr;
    if (jh && jp && jr)
        resp = static_cast<jbyteArray>(env->CallObjectMethod(c->transporte, c->peticion, jh, jp, jr,
                                                             static_cast<jint>(plazo_ms), static_cast<jint>(para)));
    int32_t r = -1;
    if (env->ExceptionCheck()) {
        env->ExceptionClear();
    } else if (resp) {
        const jsize n = env->GetArrayLength(resp);
        jbyte *d = env->GetByteArrayElements(resp, nullptr);
        if (d) {
            poner(destino, reinterpret_cast<const uint8_t *>(d), static_cast<size_t>(n));
            env->ReleaseByteArrayElements(resp, d, JNI_ABORT);
            r = 0;
        }
    }
    env->PopLocalFrame(nullptr);
    return r;
}

// Lo que se guarda en el `long` de Kotlin: el monedero y su contexto.
struct Asa {
    pm_monedero *m = nullptr;
    Ctx ctx;
};

Asa *asa(jlong h) { return reinterpret_cast<Asa *>(static_cast<intptr_t>(h)); }

jstring texto(JNIEnv *env, char *c) {
    if (!c) return nullptr;
    jstring j = env->NewStringUTF(c);
    pm_liberar(c);
    return j;
}

// Resultado de crear/abrir: [asa, código] en long[]; el error en `error[0]`.
jlongArray nacido(JNIEnv *env, Asa *a, pm_monedero *m, int32_t codigo, char *error, jobjectArray errorSalida) {
    if (!m) {
        if (a->ctx.transporte) env->DeleteGlobalRef(a->ctx.transporte);
        delete a;
        if (errorSalida && env->GetArrayLength(errorSalida) > 0) {
            jstring e = env->NewStringUTF(error ? error : "no se pudo abrir");
            env->SetObjectArrayElement(errorSalida, 0, e);
        }
        pm_liberar(error);
        a = nullptr;
    } else {
        a->m = m;
    }
    jlong v[2] = {static_cast<jlong>(reinterpret_cast<intptr_t>(a)), static_cast<jlong>(m ? PM_OK : codigo)};
    jlongArray r = env->NewLongArray(2);
    if (r) env->SetLongArrayRegion(r, 0, 2, v);
    return r;
}

Asa *prepararAsa(JNIEnv *env, jobject transporte) {
    auto *a = new Asa();
    if (transporte) {
        a->ctx.transporte = env->NewGlobalRef(transporte);
        jclass k = env->GetObjectClass(transporte);
        a->ctx.peticion = env->GetMethodID(k, "peticion", "(Ljava/lang/String;Ljava/lang/String;[BII)[B");
        env->DeleteLocalRef(k);
        if (!a->ctx.peticion) env->ExceptionClear();
    }
    return a;
}

}  // namespace

#define JNI_FN(tipo, nombre) JNIEXPORT tipo JNICALL Java_es_secureaudit_p2pmsg_monero_MoneroNativo_##nombre

extern "C" {

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *) {
    g_vm = vm;
    return JNI_VERSION_1_6;
}

JNI_FN(jstring, nativeVersion)(JNIEnv *env, jclass) { return env->NewStringUTF(pm_version()); }

JNI_FN(jlongArray, nativeCrear)(JNIEnv *env, jclass, jstring ruta, jbyteArray contrasena, jint red, jlong altura,
                               jstring idioma, jobject transporte, jobjectArray error) {
    Cadena r(env, ruta), i(env, idioma);
    Secreto c(env, contrasena);
    Asa *a = prepararAsa(env, transporte);
    int32_t codigo = PM_OK;
    char *e = nullptr;
    pm_monedero *m = pm_crear(r.s.c_str(), c.datos(), c.largo(), red, static_cast<uint64_t>(altura), i.s.c_str(),
                              transporteJni, &a->ctx, &codigo, &e);
    return nacido(env, a, m, codigo, e, error);
}

JNI_FN(jlongArray, nativeRestaurar)(JNIEnv *env, jclass, jstring ruta, jbyteArray contrasena, jint red,
                                   jbyteArray semilla, jlong altura, jobject transporte, jobjectArray error) {
    Cadena r(env, ruta);
    Secreto c(env, contrasena), s(env, semilla);
    Asa *a = prepararAsa(env, transporte);
    int32_t codigo = PM_OK;
    char *e = nullptr;
    pm_monedero *m = pm_restaurar(r.s.c_str(), c.datos(), c.largo(), red, reinterpret_cast<const char *>(s.datos()),
                                  s.largo(), static_cast<uint64_t>(altura), transporteJni, &a->ctx, &codigo, &e);
    return nacido(env, a, m, codigo, e, error);
}

JNI_FN(jlongArray, nativeAbrir)(JNIEnv *env, jclass, jstring ruta, jbyteArray contrasena, jint red,
                               jobject transporte, jobjectArray error) {
    Cadena r(env, ruta);
    Secreto c(env, contrasena);
    Asa *a = prepararAsa(env, transporte);
    int32_t codigo = PM_OK;
    char *e = nullptr;
    pm_monedero *m = pm_abrir(r.s.c_str(), c.datos(), c.largo(), red, transporteJni, &a->ctx, &codigo, &e);
    return nacido(env, a, m, codigo, e, error);
}

JNI_FN(jint, nativeConectar)(JNIEnv *env, jclass, jlong h, jstring nodo) {
    Cadena n(env, nodo);
    return pm_conectar(asa(h)->m, n.s.c_str());
}

JNI_FN(jlong, nativeAlturaNodo)(JNIEnv *, jclass, jlong h) {
    return static_cast<jlong>(pm_altura_nodo(asa(h)->m));
}

JNI_FN(jlongArray, nativeSincronizar)(JNIEnv *env, jclass, jlong h) {
    uint64_t b = 0;
    const int32_t r = pm_sincronizar(asa(h)->m, &b);
    jlong v[2] = {static_cast<jlong>(r), static_cast<jlong>(b)};
    jlongArray a = env->NewLongArray(2);
    if (a) env->SetLongArrayRegion(a, 0, 2, v);
    return a;
}

JNI_FN(jlong, nativeAlturaSincronizada)(JNIEnv *, jclass, jlong h) {
    return static_cast<jlong>(pm_altura_sincronizada(asa(h)->m));
}

JNI_FN(jlongArray, nativeSaldo)(JNIEnv *env, jclass, jlong h) {
    uint64_t t = 0, d = 0;
    const int32_t r = pm_saldo(asa(h)->m, &t, &d);
    jlong v[3] = {static_cast<jlong>(r), static_cast<jlong>(t), static_cast<jlong>(d)};
    jlongArray a = env->NewLongArray(3);
    if (a) env->SetLongArrayRegion(a, 0, 3, v);
    return a;
}

JNI_FN(jstring, nativeDireccion)(JNIEnv *env, jclass, jlong h) { return texto(env, pm_direccion(asa(h)->m)); }

// Devuelve "índice:dirección".
JNI_FN(jstring, nativeSubdireccionNueva)(JNIEnv *env, jclass, jlong h, jstring etiqueta) {
    Cadena e(env, etiqueta);
    uint32_t i = 0;
    char *d = pm_subdireccion_nueva(asa(h)->m, e.s.c_str(), &i);
    if (!d) return nullptr;
    std::string s = std::to_string(i) + ":" + d;
    pm_liberar(d);
    return env->NewStringUTF(s.c_str());
}

JNI_FN(jstring, nativeSubdirecciones)(JNIEnv *env, jclass, jlong h) { return texto(env, pm_subdirecciones(asa(h)->m)); }

JNI_FN(jbyteArray, nativeSemilla)(JNIEnv *env, jclass, jlong h) {
    char *s = pm_semilla(asa(h)->m);
    if (!s) return nullptr;
    const size_t n = std::strlen(s);
    jbyteArray a = env->NewByteArray(static_cast<jsize>(n));
    if (a) env->SetByteArrayRegion(a, 0, static_cast<jsize>(n), reinterpret_cast<const jbyte *>(s));
    pm_liberar(s);
    return a;
}

JNI_FN(jlong, nativeAlturaInicio)(JNIEnv *, jclass, jlong h) {
    return static_cast<jlong>(pm_altura_inicio(asa(h)->m));
}

JNI_FN(jstring, nativeHistorial)(JNIEnv *env, jclass, jlong h) { return texto(env, pm_historial(asa(h)->m)); }

JNI_FN(jstring, nativeClaveTx)(JNIEnv *env, jclass, jlong h, jstring txid) {
    Cadena t(env, txid);
    return texto(env, pm_clave_tx(asa(h)->m, t.s.c_str()));
}

// La nota llega en bytes UTF-8 de verdad: GetStringUTFChars da UTF-8
// «modificado», que parte en dos los emojis.
JNI_FN(jint, nativePonerNota)(JNIEnv *env, jclass, jlong h, jstring txid, jbyteArray nota) {
    Cadena t(env, txid);
    std::string n;
    if (nota) {
        const jsize largo = env->GetArrayLength(nota);
        n.resize(static_cast<size_t>(largo));
        if (largo > 0) env->GetByteArrayRegion(nota, 0, largo, reinterpret_cast<jbyte *>(&n[0]));
    }
    return pm_poner_nota(asa(h)->m, t.s.c_str(), n.c_str());
}

JNI_FN(jlongArray, nativePrepararEnvio)(JNIEnv *env, jclass, jlong h, jstring direccion, jlong importe,
                                       jint prioridad) {
    Cadena d(env, direccion);
    uint64_t c = 0;
    const int32_t r = pm_preparar_envio(asa(h)->m, d.s.c_str(), static_cast<uint64_t>(importe),
                                        static_cast<uint32_t>(prioridad), &c);
    jlong v[2] = {static_cast<jlong>(r), static_cast<jlong>(c)};
    jlongArray a = env->NewLongArray(2);
    if (a) env->SetLongArrayRegion(a, 0, 2, v);
    return a;
}

// Devuelve [código, txid, clave de la transacción].
JNI_FN(jobjectArray, nativeConfirmarEnvio)(JNIEnv *env, jclass, jlong h, jstring direccion, jlong importe) {
    Cadena d(env, direccion);
    char *txid = nullptr, *clave = nullptr;
    const int32_t r = pm_confirmar_envio(asa(h)->m, d.s.c_str(), static_cast<uint64_t>(importe), &txid, &clave);
    jclass k = env->FindClass("java/lang/String");
    jobjectArray a = env->NewObjectArray(3, k, nullptr);
    if (a) {
        env->SetObjectArrayElement(a, 0, env->NewStringUTF(std::to_string(r).c_str()));
        if (txid) env->SetObjectArrayElement(a, 1, env->NewStringUTF(txid));
        if (clave) env->SetObjectArrayElement(a, 2, env->NewStringUTF(clave));
    }
    pm_liberar(txid);
    pm_liberar(clave);
    return a;
}

// Devuelve [código, recibido, en_pool, confirmaciones].
JNI_FN(jlongArray, nativeComprobarPago)(JNIEnv *env, jclass, jlong h, jstring txid, jstring clave,
                                       jstring direccion) {
    Cadena t(env, txid), c(env, clave), d(env, direccion);
    uint64_t rec = 0, conf = 0;
    int32_t pool = 0;
    const int32_t r = pm_comprobar_pago(asa(h)->m, t.s.c_str(), c.s.c_str(), d.s.c_str(), &rec, &pool, &conf);
    jlong v[4] = {static_cast<jlong>(r), static_cast<jlong>(rec), static_cast<jlong>(pool), static_cast<jlong>(conf)};
    jlongArray a = env->NewLongArray(4);
    if (a) env->SetLongArrayRegion(a, 0, 4, v);
    return a;
}

JNI_FN(jint, nativeValidarDireccion)(JNIEnv *env, jclass, jint red, jstring direccion) {
    Cadena d(env, direccion);
    return pm_validar_direccion(red, d.s.c_str());
}

JNI_FN(jint, nativeGuardar)(JNIEnv *, jclass, jlong h) { return pm_guardar(asa(h)->m); }

JNI_FN(void, nativeParar)(JNIEnv *, jclass, jlong h) { pm_parar(asa(h)->m); }

JNI_FN(void, nativeCerrar)(JNIEnv *env, jclass, jlong h) {
    Asa *a = asa(h);
    if (!a) return;
    pm_cerrar(a->m);  // el hilo dueño ya ha terminado: nadie usa el contexto
    if (a->ctx.transporte) env->DeleteGlobalRef(a->ctx.transporte);
    delete a;
}

JNI_FN(jstring, nativeError)(JNIEnv *env, jclass, jlong h) { return env->NewStringUTF(pm_error(asa(h)->m)); }

}  // extern "C"
