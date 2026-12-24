// Sustitutos vacíos del minero de Monero y de RandomX (2026-12-21,
// implementacion.md §4.196).
//
// El monedero no mina ni comprueba la prueba de trabajo, pero wallet2 enlaza
// con un fichero del nodo (cryptonote_tx_utils.cpp) que nombra a la cadena de
// bloques (blockchain.cpp) y a RandomX (rx-slow-hash.c). Aunque nadie los
// llame, el enlazador traía detrás medio nodo: el minero (miner.cpp), RandomX
// entero, la cola de transacciones y la base de datos, con sus textos y sus
// tablas, y los antivirus marcaban la biblioteca como «minero de criptomonedas».
//
// Este fichero define los pocos nombres por los que entraba todo eso. Como va
// delante de las bibliotecas en la orden de enlace, el enlazador ya no saca
// esos ficheros de sus archivos. Hace falta además parchear-genesis.py, que
// quita la única llamada directa al minero. Los guiones comprueban en el mapa
// del enlace que nada de ello entra.
//
// Ninguno de estos caminos se ejecuta desde el monedero. Si alguno llegara a
// ejecutarse sería un fallo nuestro, y es mejor que se vea: abort().
//
// Las dos únicas que sí se llaman son rx_slow_hash_allocate_state() y
// rx_slow_hash_free_state(), desde slow-hash.c (CryptoNight, con el que
// wallet2 deriva la clave del fichero del monedero). En Monero la primera
// está vacía y la segunda solo destruye las máquinas de RandomX que se
// hubieran creado; aquí no se crea ninguna, así que vacías hacen lo mismo.
#include <cstdint>
#include <cstdlib>
#include "cryptonote_core/blockchain.h"

extern "C" {
void rx_slow_hash_allocate_state(void) {}
void rx_slow_hash_free_state(void) {}
uint64_t rx_seedheight(const uint64_t) { std::abort(); }
void rx_seedheights(const uint64_t, uint64_t *, uint64_t *) { std::abort(); }
void rx_set_main_seedhash(const char *, size_t) { std::abort(); }
void rx_slow_hash(const char *, const void *, size_t, char *) { std::abort(); }
void rx_set_miner_thread(uint32_t, size_t) { std::abort(); }
uint32_t rx_get_miner_thread(void) { std::abort(); }
}

namespace cryptonote {
// Lo único del nodo que nombra lo que el monedero usa de cryptonote_tx_utils.cpp
// (dentro de get_block_longhash, que el monedero no llama). Con este nombre
// aquí, el enlazador no saca blockchain.cpp.o, y detrás de él no vienen el
// núcleo del nodo (cryptonote_core.cpp.o, que es quien nombra al minero), la
// cola de transacciones ni la base de datos de la cadena.
crypto::hash Blockchain::get_pending_block_id_by_height(uint64_t) const { std::abort(); }
}
