// Prueba de la frontera C (privchat_monero.h) sin JVM, contra un monerod
// --regtest local. Solo regtest. Uso: prueba_frontera <dir> <puerto>
#include "../privchat_monero.h"

#include <netdb.h>
#include <sys/socket.h>
#include <unistd.h>

#include <cstdio>
#include <cstring>
#include <string>

static int32_t tcp(void *, const char *host, const char *puerto, const uint8_t *p, size_t n, uint32_t plazo,
                   int32_t, pm_poner_fn poner, void *destino) {
    addrinfo pistas{}, *res = nullptr;
    pistas.ai_socktype = SOCK_STREAM;
    if (getaddrinfo(host, puerto, &pistas, &res) != 0 || !res) return -1;
    int s = socket(res->ai_family, res->ai_socktype, res->ai_protocol);
    timeval tv{static_cast<long>(plazo / 1000), 0};
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    bool ok = connect(s, res->ai_addr, res->ai_addrlen) == 0;
    freeaddrinfo(res);
    size_t hecho = 0;
    while (ok && hecho < n) { ssize_t k = send(s, p + hecho, n - hecho, 0); if (k <= 0) ok = false; else hecho += k; }
    char buf[65536];
    while (ok) { ssize_t k = recv(s, buf, sizeof buf, 0); if (k < 0) ok = false; else if (k == 0) break; else poner(destino, (uint8_t *)buf, k); }
    close(s);
    return ok ? 0 : -1;
}

int main(int argc, char **argv) {
    if (argc < 3) return 2;
    std::string ruta = std::string(argv[1]) + "/a", nodo = std::string("127.0.0.1:") + argv[2];
    const char *clave = "prueba";
    int32_t c = 0;
    char *e = nullptr;
    std::printf("version=%s\n", pm_version());
    std::fflush(stdout);
    pm_monedero *m = pm_crear(ruta.c_str(), (const uint8_t *)clave, std::strlen(clave), PM_RED_REGTEST, 0, "English",
                              tcp, nullptr, &c, &e);
    std::printf("crear=%s codigo=%d error=%s\n", m ? "ok" : "no", c, e ? e : "");
    std::fflush(stdout);
    if (!m) return 1;
    std::printf("conectar=%d %s\n", pm_conectar(m, nodo.c_str()), pm_error(m));
    std::printf("altura_nodo=%llu\n", (unsigned long long)pm_altura_nodo(m));
    char *d = pm_direccion(m);
    std::printf("direccion=%s\n", d ? d : "(null)");
    uint64_t b = 0;
    std::printf("sincronizar=%d bloques=%llu %s\n", pm_sincronizar(m, &b), (unsigned long long)b, pm_error(m));
    pm_liberar(d);
    pm_cerrar(m);
    std::printf("FIN\n");
    return 0;
}
