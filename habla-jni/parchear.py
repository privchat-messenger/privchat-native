#!/usr/bin/env python3
"""Parche de PrivChat a sherpa-onnx 2.0.3 (commit 38016c6e0622e90bf417c35e8b47e0eb805af417).

sherpa-onnx carga los modelos de Supertonic por RUTA de fichero. PrivChat los
guarda cifrados y no escribe nunca el modelo en claro en el disco
(docs/diseno-traduccion-chats.md §11), así que hace falta cargarlos desde
memoria. El parche es mínimo y no cambia nada para quien use rutas normales:

1. `csrc/file-utils.cc`: una tabla de «ficheros en memoria». `FileExists` y
   `ReadFile` miran primero ahí. Las rutas de la tabla empiezan por `/pcmem/`.
2. `csrc/offline-tts-supertonic-model.cc`: si los modelos están en la tabla,
   las cuatro sesiones de onnxruntime se crean desde el búfer en vez de
   pedirle a onnxruntime que abra la ruta.
3. `csrc/macros.h`: `SHERPA_ONNX_EXIT` lanza una excepción en vez de llamar a
   `_Exit`: un modelo que no carga no cierra la app.
4. `csrc/session.cc`: sin NNAPI en Android. La onnxruntime estática que se
   enlaza no lo trae (ni su cabecera), y PrivChat solo usa la CPU.

Uso: parchear.py <carpeta de sherpa-onnx>     (se puede repetir: no hace nada la segunda vez)
"""
import os, subprocess, sys

COMMIT = "38016c6e0622e90bf417c35e8b47e0eb805af417"
MARCA = "PRIVCHAT_PARCHEADO"


def cambiar(ruta, viejo, nuevo):
    s = open(ruta, encoding="utf-8").read()
    if s.count(viejo) != 1:
        sys.exit(f"{ruta}: el texto esperado aparece {s.count(viejo)} veces; ¿es el commit fijado?")
    open(ruta, "w", encoding="utf-8", newline="\n").write(s.replace(viejo, nuevo))


def sin_nnapi(raiz):
    """El punto 4. Aparte y repetible: se añadió con el árbol ya parcheado."""
    se = os.path.join(raiz, "sherpa-onnx", "csrc", "session.cc")
    s = open(se, encoding="utf-8").read()
    if "PrivChat: sin NNAPI" in s:
        return
    viejo = "#if __ANDROID_API__ >= 27\n"
    if s.count(viejo) < 1:
        sys.exit("session.cc: no encuentro las guardas de NNAPI; ¿es el commit fijado?")
    open(se, "w", encoding="utf-8", newline="\n").write(
        s.replace(viejo, "#if 0  // PrivChat: sin NNAPI (era __ANDROID_API__ >= 27)\n"))


def main():
    raiz = sys.argv[1]
    if os.path.exists(os.path.join(raiz, MARCA)):
        sin_nnapi(raiz)
        print("ya estaba parcheado"); return
    hay = None
    if os.path.exists(os.path.join(raiz, "COMMIT")):
        hay = open(os.path.join(raiz, "COMMIT")).read().strip()
    else:
        hay = subprocess.run(["git", "-C", raiz, "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    if hay != COMMIT:
        sys.exit(f"sherpa-onnx no está en el commit fijado ({hay})")
    fu = os.path.join(raiz, "sherpa-onnx", "csrc", "file-utils.cc")
    cambiar(fu, "bool FileExists(const std::string &filename) {\n", '''// --- PrivChat: ficheros en memoria (ver habla-jni/parchear.py) ---
namespace {
std::mutex &PcMemMutex() {
  static std::mutex m;
  return m;
}
std::unordered_map<std::string, std::vector<char>> &PcMemTabla() {
  static std::unordered_map<std::string, std::vector<char>> t;
  return t;
}
}  // namespace

extern "C" int PrivChatMemPoner(const char *nombre, const char *datos,
                                size_t n) {
  if (!nombre || (!datos && n)) return 0;
  try {
    std::vector<char> copia(datos, datos + n);
    std::lock_guard<std::mutex> lock(PcMemMutex());
    PcMemTabla()[nombre] = std::move(copia);
    return 1;
  } catch (...) {
    return 0;
  }
}

extern "C" void PrivChatMemVaciar(void) {
  std::lock_guard<std::mutex> lock(PcMemMutex());
  PcMemTabla().clear();
}

extern "C" int PrivChatMemHay(const char *nombre) {
  if (!nombre) return 0;
  std::lock_guard<std::mutex> lock(PcMemMutex());
  return PcMemTabla().count(nombre) ? 1 : 0;
}
// --- fin PrivChat ---

bool FileExists(const std::string &filename) {
  if (PrivChatMemHay(filename.c_str())) return true;
''')
    cambiar(fu, '''std::vector<char> ReadFile(const std::string &filename) {
  if (filename.empty()) {
    return {};
  }
''', '''std::vector<char> ReadFile(const std::string &filename) {
  if (filename.empty()) {
    return {};
  }

  {
    // PrivChat: de la tabla en memoria, si está.
    std::lock_guard<std::mutex> lock(PcMemMutex());
    auto it = PcMemTabla().find(filename);
    if (it != PcMemTabla().end()) return it->second;
  }
''')
    s = open(fu, encoding="utf-8").read()
    primero = s.index("#include")
    s = s[:primero] + "#include <mutex>\n#include <unordered_map>\n#include <vector>\n" + s[primero:]
    open(fu, "w", encoding="utf-8", newline="\n").write(s)

    mo = os.path.join(raiz, "sherpa-onnx", "csrc", "offline-tts-supertonic-model.cc")
    cambiar(mo, '''  void LoadModels() {
    dp_sess_ = std::make_unique<Ort::Session>(''', '''  void LoadModels() {
    if (PrivChatMemHay(config_.supertonic.duration_predictor.c_str())) {
      // PrivChat: los cuatro modelos, desde memoria (ver habla-jni/parchear.py).
      {
        auto b = ReadFile(config_.supertonic.duration_predictor);
        InitDurationPredictor(b.data(), b.size());
      }
      {
        auto b = ReadFile(config_.supertonic.text_encoder);
        InitTextEncoder(b.data(), b.size());
      }
      {
        auto b = ReadFile(config_.supertonic.vector_estimator);
        InitVectorEstimator(b.data(), b.size());
      }
      {
        auto b = ReadFile(config_.supertonic.vocoder);
        InitVocoder(b.data(), b.size());
      }
      return;
    }
    dp_sess_ = std::make_unique<Ort::Session>(''')
    s = open(mo, encoding="utf-8").read()
    marca = "namespace sherpa_onnx {"
    if s.count(marca) < 1:
        sys.exit("offline-tts-supertonic-model.cc: no encuentro el espacio de nombres")
    i = s.index(marca)
    s = s[:i] + 'extern "C" int PrivChatMemHay(const char *nombre);\n\n' + s[i:]
    open(mo, "w", encoding="utf-8", newline="\n").write(s)
    # 3. Un modelo que no carga no puede cerrar la app entera: en vez de
    #    `_Exit`, una excepción que habla-jni/src/sherpa.cpp recoge.
    ma = os.path.join(raiz, "sherpa-onnx", "csrc", "macros.h")
    m = open(ma, encoding="utf-8").read()
    if m.count("_Exit(code);") != 1:
        sys.exit("macros.h: no encuentro el _Exit de SHERPA_ONNX_EXIT; ¿es el commit fijado?")
    m = m.replace("_Exit(code);", 'throw std::runtime_error("sherpa-onnx"); /* PrivChat */')
    primero = m.index("#include")
    m = m[:primero] + "#include <stdexcept>  // PrivChat\n" + m[primero:]
    open(ma, "w", encoding="utf-8", newline="\n").write(m)
    sin_nnapi(raiz)
    open(os.path.join(raiz, MARCA), "w").write(COMMIT + "\n")
    print("parcheado")


if __name__ == "__main__":
    main()
