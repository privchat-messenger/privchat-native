"""El bloque génesis sin pasar por el minero (2026-12-21, implementacion.md §4.196).

wallet2 calcula el bloque génesis con generate_genesis_block(), y esa función
llama a miner::find_nonce_for_given_block() con dificultad 1. Con dificultad 1
vale el primer nonce que se prueba, así que la llamada no cambia nada del
bloque: solo calcula un hash que se tira y, al salir, hace
bl.invalidate_hashes(), que la línea siguiente ya hace de todos modos.

Pero esa llamada es lo único que ata el monedero al minero de Monero
(miner.cpp) y, por get_block_longhash(), a RandomX entero. Un monedero ni mina
ni comprueba la prueba de trabajo; con la llamada fuera y --gc-sections en el
enlace, nada de eso llega a la biblioteca, y los antivirus dejan de ver un
«minero» donde no lo hay.

El bloque que sale es el mismo byte a byte: lo comprueban las pruebas de
regtest y de la red real, porque un génesis distinto no casa con el del nodo.

Idempotente. Uso: python3 parchear-genesis.py <raíz de monero>
"""
import os
import sys

raiz = sys.argv[1]
cpp = os.path.join(raiz, "src", "cryptonote_core", "cryptonote_tx_utils.cpp")
s = open(cpp).read()
viejo = (
    "    miner::find_nonce_for_given_block([](const cryptonote::block &b, uint64_t height, "
    "const crypto::hash *seed_hash, unsigned int threads, crypto::hash &hash){\n"
    "      return cryptonote::get_block_longhash(NULL, b, hash, height, seed_hash, threads);\n"
    "    }, bl, 1, 0, NULL);\n"
)
nuevo = "    // PrivChat: sin buscar nonce (dificultad 1: valía el primero); ver parchear-genesis.py\n"
if nuevo not in s:
    assert s.count(viejo) == 1, "cryptonote_tx_utils.cpp: no encontrado"
    open(cpp, "w").write(s.replace(viejo, nuevo))
    print("cryptonote_tx_utils.cpp: génesis sin el minero")
