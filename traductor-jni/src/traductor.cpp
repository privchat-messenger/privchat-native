// PrivChat — envoltura C de bergamot-translator. Ver privchat_traductor.h.
#include "privchat_traductor.h"

#include <cstdio>
#include <cstring>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "translator/definitions.h"
#include "translator/response.h"
#include "translator/response_options.h"
#include "translator/service.h"
#include "translator/translation_model.h"

using marian::bergamot::AlignedMemory;
using marian::bergamot::BlockingService;
using marian::bergamot::MemoryBundle;
using marian::bergamot::Response;
using marian::bergamot::ResponseOptions;
using marian::bergamot::TranslationModel;

namespace {

// Topes de la frontera: nada de fuera manda más que esto.
const size_t TOPE_MODELO = 96u << 20;   // el mayor de Mozilla ronda 57 MB
const size_t TOPE_LISTA = 32u << 20;
const size_t TOPE_VOCAB = 8u << 20;
const size_t TOPE_TEXTO = 64u << 10;    // un mensaje de PrivChat cabe de sobra
const int TOPE_CARGADOS = 2;            // presupuesto de memoria (diseño §12)

// La misma configuración con la que se midió en la F0 (y la de Firefox):
// un hilo, haz de 1, enteros de 8 bits. Todo va por memoria: los nombres de
// «vocabs» no se abren nunca (Marian solo los usa como etiquetas al montar la
// capa de entrada, y sin ellos lee fuera de la lista y revienta).
const char *CONFIG =
    "vocabs: [v.spm, v.spm]\n"
    "beam-size: 1\n"
    "normalize: 1.0\n"
    "word-penalty: 0\n"
    "max-length-break: 128\n"
    "mini-batch-words: 1024\n"
    "workspace: 128\n"
    "max-length-factor: 2.0\n"
    "skip-cost: true\n"
    "cpu-threads: 0\n"
    "quiet: true\n"
    "quiet-translation: true\n"
    "gemm-precision: int8shiftAlphaAll\n"
    "alignment: soft\n";

std::mutex cerrojo;
// En el montón y sin destructor al salir del proceso, a propósito: con un
// modelo aún cargado, destruirlos en la salida (tras los estáticos de Marian)
// lanza, y el manejador de `terminate` de Marian vuelve a lanzar: en macOS la
// JVM acababa con SIGABRT («terminate_handler unexpectedly threw an
// exception», medido el 05-12-2026 con y sin `pc_trad_soltar` antes de salir).
// La memoria la recoge el sistema; `pc_trad_soltar` sigue liberándola en vida.
std::unique_ptr<BlockingService> &servicio = *new std::unique_ptr<BlockingService>();
std::map<int64_t, std::shared_ptr<TranslationModel>> &modelos =
    *new std::map<int64_t, std::shared_ptr<TranslationModel>>();
int64_t siguiente = 1;

void anotar(char *err, size_t n, const char *que) {
  if (err && n) std::snprintf(err, n, "%s", que);
}

AlignedMemory copiar(const uint8_t *p, size_t n, size_t alineacion) {
  AlignedMemory m(n, alineacion);
  std::memcpy(m.begin(), p, n);
  return m;
}

}  // namespace

extern "C" {

int64_t pc_trad_cargar(const uint8_t *modelo, size_t n_modelo, const uint8_t *lista, size_t n_lista,
                       const uint8_t *vocab_origen, size_t n_vocab_origen, const uint8_t *vocab_destino,
                       size_t n_vocab_destino, char *err, size_t n_err) {
  if (!modelo || !lista || !vocab_origen || n_modelo == 0 || n_lista == 0 || n_vocab_origen == 0 ||
      n_modelo > TOPE_MODELO || n_lista > TOPE_LISTA || n_vocab_origen > TOPE_VOCAB ||
      n_vocab_destino > TOPE_VOCAB) {
    anotar(err, n_err, "argumentos");
    return 0;
  }
  std::lock_guard<std::mutex> g(cerrojo);
  if ((int)modelos.size() >= TOPE_CARGADOS) {
    anotar(err, n_err, "demasiados modelos");
    return 0;
  }
  try {
    if (!servicio) {
      BlockingService::Config c;
      c.cacheSize = 0;
      c.logger.level = "off";
      servicio.reset(new BlockingService(c));
    }
    MemoryBundle lote;
    lote.models.emplace_back(copiar(modelo, n_modelo, 256));
    lote.shortlist = copiar(lista, n_lista, 64);
    auto vo = std::make_shared<AlignedMemory>(copiar(vocab_origen, n_vocab_origen, 64));
    lote.vocabs.push_back(vo);
    // Vocabulario compartido (lo normal): la misma memoria dos veces.
    if (vocab_destino && n_vocab_destino)
      lote.vocabs.push_back(std::make_shared<AlignedMemory>(copiar(vocab_destino, n_vocab_destino, 64)));
    else
      lote.vocabs.push_back(vo);
    auto m = std::make_shared<TranslationModel>(std::string(CONFIG), std::move(lote));
    int64_t id = siguiente++;
    modelos[id] = m;
    return id;
  } catch (const std::exception &e) {
    anotar(err, n_err, e.what());
  } catch (...) {
    anotar(err, n_err, "fallo al cargar");
  }
  return 0;
}

char *pc_trad_traducir(int64_t id, const char *texto, char *err, size_t n_err) {
  if (!texto) {
    anotar(err, n_err, "argumentos");
    return nullptr;
  }
  size_t n = strnlen(texto, TOPE_TEXTO + 1);
  if (n > TOPE_TEXTO) {
    anotar(err, n_err, "texto demasiado largo");
    return nullptr;
  }
  std::lock_guard<std::mutex> g(cerrojo);
  auto it = modelos.find(id);
  if (it == modelos.end() || !servicio) {
    anotar(err, n_err, "modelo desconocido");
    return nullptr;
  }
  try {
    std::vector<std::string> entrada;
    entrada.emplace_back(texto, n);
    std::vector<ResponseOptions> opciones(1);  // texto llano, fiel a la estructura
    std::vector<Response> r = servicio->translateMultiple(it->second, std::move(entrada), opciones);
    if (r.size() != 1) {
      anotar(err, n_err, "sin respuesta");
      return nullptr;
    }
    const std::string &t = r[0].target.text;
    char *sal = static_cast<char *>(std::malloc(t.size() + 1));
    if (!sal) {
      anotar(err, n_err, "sin memoria");
      return nullptr;
    }
    std::memcpy(sal, t.data(), t.size());
    sal[t.size()] = 0;
    return sal;
  } catch (const std::exception &e) {
    anotar(err, n_err, e.what());
  } catch (...) {
    anotar(err, n_err, "fallo al traducir");
  }
  return nullptr;
}

void pc_trad_liberar(char *texto) { std::free(texto); }

int pc_trad_soltar(int64_t id) {
  std::lock_guard<std::mutex> g(cerrojo);
  int habia = (int)modelos.erase(id);
  // Sin modelos, se suelta también el servicio: devuelve su memoria.
  if (modelos.empty()) servicio.reset();
  return habia;
}

int pc_trad_cargados(void) {
  std::lock_guard<std::mutex> g(cerrojo);
  return (int)modelos.size();
}

}  // extern "C"
