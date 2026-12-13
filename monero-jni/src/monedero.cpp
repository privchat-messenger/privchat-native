// privchat-monero: el monedero de Monero sobre wallet2 oficial
// (docs/diseno-monedero-monero.md §2.1, §4.1). La frontera C está en
// privchat_monero.h; la JNI, en jni.cpp.
//
// Dos piezas que hay que entender antes de tocar esto:
//
//  1. `ClienteDelegado`: el cliente HTTP que wallet2 recibe por su fábrica.
//     No abre sockets: arma cada petición y se la da a la función de
//     transporte del llamador (arti en la app, TCP en las pruebas). Así toda
//     la red del monedero pasa por un solo sitio (fase 0, §13.2).
//  2. `Hilo`: el hilo dueño. wallet2 no es seguro entre hilos y refresh()
//     bloquea; cada pm_* pone su trabajo en la fila del monedero y espera.
//     Solo pm_parar entra sin fila: wallet2::shutdown() es atómico y corta
//     un refresco en vuelo (riesgo 5 del §10).
#include "../privchat_monero.h"

#include "wallet/wallet2.h"
#include "net/abstract_http_client.h"
#include "net/http_base.h"
#include "cryptonote_basic/cryptonote_basic_impl.h"
#include "cryptonote_basic/cryptonote_format_utils.h"
#include "mnemonics/electrum-words.h"
#include "string_tools.h"

#include <atomic>
#include <condition_variable>
#include <cstdio>
#include <cstring>
#include <deque>
#include <functional>
#include <future>
#include <memory>
#include <mutex>
#include <sstream>
#include <string>
#include <thread>

namespace http = epee::net_utils::http;

namespace {

// Tope de una respuesta del nodo: getblocks.bin trae varios MB por petición
// (§4.1); por encima de esto es un nodo que miente o se ha vuelto loco.
constexpr size_t TOPE_RESPUESTA = 64u * 1024u * 1024u;

// Una nota de la persona sobre un movimiento: de sobra para una frase, y no más.
constexpr size_t TOPE_NOTA = 1000;

// El tope de la tarifa por byte (§19), en piconeros. En la escala de 2021
// (blockchain.cpp, get_dynamic_base_fee_estimate_2021_scaling) la tarifa baja
// cuando los bloques crecen, así que lo más alto que puede pedir un nodo
// honrado es con la mediana mínima (300 000 bytes) y la recompensa de cola
// (0,6 XMR, fija desde 2022): Fl = 20 000, Fn = 4·Fl, Fm = 16·Fl y Fh <= 12,5·Fm.
// Con margen ×2 por el redondeo. Solo en la principal: en stagenet y regtest la
// recompensa no es la de cola y la cuenta no vale (0 = sin tope).
uint64_t topePorByte(int32_t red, uint32_t prioridad) {
    if (red != PM_RED_PRINCIPAL) return 0;
    switch (prioridad) {
        case 1: return 2 * 20000ull;
        case 2: return 2 * 80000ull;
        case 3: return 2 * 320000ull;
        default: return 2 * 4000000ull;
    }
}

char *copiar(const std::string &s) {
    char *c = static_cast<char *>(std::malloc(s.size() + 1));
    if (!c) return nullptr;
    std::memcpy(c, s.data(), s.size());
    c[s.size()] = '\0';
    return c;
}

char *copiar(const epee::wipeable_string &s) {
    char *c = static_cast<char *>(std::malloc(s.size() + 1));
    if (!c) return nullptr;
    std::memcpy(c, s.data(), s.size());
    c[s.size()] = '\0';
    return c;
}

cryptonote::network_type tipoRed(int32_t red) {
    switch (red) {
        case PM_RED_PRINCIPAL: return cryptonote::MAINNET;
        case PM_RED_STAGENET: return cryptonote::STAGENET;
        case PM_RED_REGTEST: return cryptonote::MAINNET;  // formato de la principal, cadena local
        default: throw std::runtime_error("red no permitida en esta versión");
    }
}

// ------------------------------------------------------------ el transporte

struct Transporte {
    pm_transporte_fn fn = nullptr;
    void *ctx = nullptr;
    std::atomic<bool> parado{false};
};

void poner(void *destino, const uint8_t *datos, size_t largo) {
    auto *s = static_cast<std::string *>(destino);
    if (s->size() + largo > TOPE_RESPUESTA + 65536) return;  // se rechaza abajo
    s->append(reinterpret_cast<const char *>(datos), largo);
}

// Quita la codificación por trozos (Transfer-Encoding: chunked). false si
// está mal formada.
bool desTrocear(const std::string &cuerpo, std::string &salida) {
    size_t i = 0;
    for (;;) {
        size_t eol = cuerpo.find("\r\n", i);
        if (eol == std::string::npos) return false;
        size_t largo = std::strtoull(cuerpo.substr(i, eol - i).c_str(), nullptr, 16);
        i = eol + 2;
        if (largo == 0) return true;
        if (i + largo > cuerpo.size() || salida.size() + largo > TOPE_RESPUESTA) return false;
        salida.append(cuerpo, i, largo);
        i += largo + 2;
    }
}

std::string minusculas(std::string s) {
    for (auto &c : s) c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
    return s;
}

class ClienteDelegado : public http::abstract_http_client {
public:
    explicit ClienteDelegado(std::shared_ptr<Transporte> t) : t_(std::move(t)) {}

    void set_server(std::string host, std::string port, boost::optional<http::login>,
                    epee::net_utils::ssl_options_t) override {
        host_ = std::move(host);
        puerto_ = std::move(port);
    }
    bool set_proxy(const std::string &direccion) override { return direccion.empty(); }  // nunca un proxy ajeno
    void set_auto_connect(bool) override {}
    bool connect(std::chrono::milliseconds) override { conectado_ = !parado_; return conectado_; }
    bool disconnect() override { conectado_ = false; return true; }
    bool shutdown() override { parado_ = true; conectado_ = false; return true; }
    bool is_connected(bool *ssl) override { if (ssl) *ssl = false; return conectado_; }

    bool invoke(const boost::string_ref uri, const boost::string_ref method, const boost::string_ref body,
                std::chrono::milliseconds timeout, const http::http_response_info **pp,
                const http::fields_list &params) override {
        if (parado_ || t_->parado || !t_->fn || host_.empty()) return false;
        std::string p;
        p.append(method.data(), method.size()).append(" ").append(uri.data(), uri.size()).append(" HTTP/1.1\r\n");
        p += "Host: " + host_ + ":" + puerto_ + "\r\n";
        for (const auto &c : params) p += c.first + ": " + c.second + "\r\n";
        p += "Content-Length: " + std::to_string(body.size()) + "\r\nConnection: close\r\n\r\n";
        p.append(body.data(), body.size());
        const bool emitir = uri == "/sendrawtransaction" || uri == "/send_raw_transaction";
        std::string r;
        const auto plazo = static_cast<uint32_t>(std::min<int64_t>(timeout.count(), 600000));
        if (t_->fn(t_->ctx, host_.c_str(), puerto_.c_str(), reinterpret_cast<const uint8_t *>(p.data()), p.size(),
                   plazo, emitir ? PM_PARA_EMITIR : PM_PARA_SINCRONIZAR, poner, &r) != 0)
            return false;
        if (r.size() > TOPE_RESPUESTA) return false;
        return leer(r, pp);
    }
    bool invoke_get(const boost::string_ref uri, std::chrono::milliseconds timeout, const std::string &body,
                    const http::http_response_info **pp, const http::fields_list &params) override {
        return invoke(uri, "GET", body, timeout, pp, params);
    }
    bool invoke_post(const boost::string_ref uri, const std::string &body, std::chrono::milliseconds timeout,
                     const http::http_response_info **pp, const http::fields_list &params) override {
        return invoke(uri, "POST", body, timeout, pp, params);
    }
    uint64_t get_bytes_sent() const override { return 0; }
    uint64_t get_bytes_received() const override { return 0; }

private:
    bool leer(const std::string &r, const http::http_response_info **pp) {
        respuesta_.clear();
        const size_t fin = r.find("\r\n\r\n");
        if (fin == std::string::npos || r.compare(0, 5, "HTTP/") != 0) return false;
        const size_t sp = r.find(' ');
        if (sp == std::string::npos || sp > fin) return false;
        respuesta_.m_response_code = std::atoi(r.c_str() + sp + 1);
        respuesta_.m_http_ver_hi = 1;
        respuesta_.m_http_ver_lo = 1;
        bool trozos = false;
        std::istringstream cab(r.substr(0, fin));
        std::string linea;
        std::getline(cab, linea);  // la de estado
        while (std::getline(cab, linea)) {
            if (!linea.empty() && linea.back() == '\r') linea.pop_back();
            const size_t dp = linea.find(':');
            if (dp == std::string::npos) continue;
            const std::string nombre = minusculas(linea.substr(0, dp));
            std::string valor = linea.substr(dp + 1);
            while (!valor.empty() && valor.front() == ' ') valor.erase(0, 1);
            if (nombre == "content-type") {
                respuesta_.m_header_info.m_content_type = valor;
                respuesta_.m_mime_tipe = valor;
            } else if (nombre == "transfer-encoding" && minusculas(valor).find("chunked") != std::string::npos) {
                trozos = true;
            }
        }
        if (trozos) {
            if (!desTrocear(r.substr(fin + 4), respuesta_.m_body)) return false;
        } else {
            respuesta_.m_body = r.substr(fin + 4);
        }
        if (pp) *pp = &respuesta_;
        return true;
    }

    std::shared_ptr<Transporte> t_;
    std::string host_, puerto_;
    std::atomic<bool> conectado_{false}, parado_{false};
    http::http_response_info respuesta_;
};

class FabricaDelegada : public http::http_client_factory {
public:
    explicit FabricaDelegada(std::shared_ptr<Transporte> t) : t_(std::move(t)) {}
    std::unique_ptr<http::abstract_http_client> create() override {
        return std::unique_ptr<http::abstract_http_client>(new ClienteDelegado(t_));
    }

private:
    std::shared_ptr<Transporte> t_;
};

// ------------------------------------------------------------ el hilo dueño

class Hilo {
public:
    Hilo() : t_([this] { bucle(); }) {}
    ~Hilo() { terminar(); }

    // Ejecuta f en el hilo dueño y espera. Las excepciones vuelven al llamador.
    template <typename F>
    auto ejecutar(F f) -> decltype(f()) {
        using R = decltype(f());
        auto tarea = std::make_shared<std::packaged_task<R()>>(std::move(f));
        auto fut = tarea->get_future();
        {
            std::lock_guard<std::mutex> l(m_);
            if (fin_) throw std::runtime_error("monedero cerrado");
            cola_.emplace_back([tarea] { (*tarea)(); });
        }
        cv_.notify_one();
        return fut.get();
    }

    void terminar() {
        {
            std::lock_guard<std::mutex> l(m_);
            if (fin_) return;
            fin_ = true;
        }
        cv_.notify_one();
        if (t_.joinable()) t_.join();
    }

private:
    void bucle() {
        for (;;) {
            std::function<void()> f;
            {
                std::unique_lock<std::mutex> l(m_);
                cv_.wait(l, [this] { return fin_ || !cola_.empty(); });
                if (cola_.empty()) return;  // fin_ y nada pendiente
                f = std::move(cola_.front());
                cola_.pop_front();
            }
            f();
        }
    }

    std::mutex m_;
    std::condition_variable cv_;
    std::deque<std::function<void()>> cola_;
    bool fin_ = false;
    std::thread t_;
};

// El progreso de la sincronización, leído sin pasar por la fila.
class Avisos : public tools::i_wallet2_callback {
public:
    void on_new_block(uint64_t altura, const cryptonote::block &) override { altura_ = altura + 1; }
    std::atomic<uint64_t> altura_{0};
};

std::string hex(const crypto::secret_key &k) {
    return epee::string_tools::pod_to_hex(unwrap(unwrap(k)));
}

}  // namespace

// ------------------------------------------------------------ el monedero

struct pm_monedero {
    int32_t red = PM_RED_STAGENET;
    std::shared_ptr<Transporte> transporte = std::make_shared<Transporte>();
    std::unique_ptr<tools::wallet2> w;
    // Solo un monedero que llegó a abrirse (o crearse) se guarda al cerrar. Si
    // no, cerrar un intento fallido (la contraseña mala) escribía un wallet2 sin
    // cargar encima del fichero del monedero, que luego ya no abría (fase 4).
    bool cargado = false;
    // pm_parar entra desde otro hilo: lee `w` con este cerrojo, y quien lo
    // crea o lo destruye lo toma también.
    std::mutex mVida;
    Avisos avisos;
    std::string error;
    // El envío preparado y aún no emitido (pm_preparar_envio).
    std::vector<tools::wallet2::pending_tx> preparado;
    std::string preparadoDireccion;
    uint64_t preparadoImporte = 0;
    std::unique_ptr<Hilo> hilo;  // el último: se destruye el primero
};

namespace {

int32_t codigo(pm_monedero *m, const std::exception &e) {
    m->error = e.what();
    if (m->transporte->parado) return PM_PARADO;
    if (dynamic_cast<const tools::error::not_enough_money *>(&e) ||
        dynamic_cast<const tools::error::not_enough_unlocked_money *>(&e) ||
        dynamic_cast<const tools::error::tx_not_possible *>(&e))
        return PM_FONDOS;
    if (dynamic_cast<const tools::error::no_connection_to_daemon *>(&e) ||
        dynamic_cast<const tools::error::daemon_busy *>(&e))
        return PM_SIN_RED;
    if (dynamic_cast<const tools::error::invalid_password *>(&e)) return PM_CONTRASENA;
    return PM_ERROR;
}

// Ejecuta f en el hilo dueño con las excepciones convertidas en código.
template <typename F>
int32_t enHilo(pm_monedero *m, F f) {
    if (!m) return PM_ERROR;
    try {
        return m->hilo->ejecutar([m, &f]() -> int32_t {
            try {
                m->error.clear();
                return f();
            } catch (const std::exception &e) {
                return codigo(m, e);
            }
        });
    } catch (const std::exception &e) {
        m->error = e.what();
        return PM_ERROR;
    }
}

// wallet2 escribe `<ruta>.address.txt` EN CLARO, con la dirección principal,
// en toda red que no sea la principal (`create_keys_file`: m_nettype != MAINNET
// || create_address_file). Delata el monedero y su dirección sin cifrar: se
// pisa con ceros y se borra en cuanto existe (visto en el AVD, fase 2).
void sinFicheroDeDireccion(const std::string &ruta) {
    const std::string f = ruta + ".address.txt";
    FILE *h = std::fopen(f.c_str(), "r+b");
    if (h) {
        std::fseek(h, 0, SEEK_END);
        const long n = std::ftell(h);
        std::fseek(h, 0, SEEK_SET);
        for (long i = 0; i < n; ++i) std::fputc(0, h);
        std::fflush(h);
        std::fclose(h);
    }
    std::remove(f.c_str());
}

// Las regtest y lo que la principal deja fijo (§13.4).
void ajustesDeRed(pm_monedero *m) {
    if (m->red == PM_RED_REGTEST) {
        m->w->allow_mismatched_daemon_version(true);
        m->w->segregate_pre_fork_outputs(false);
    }
}

// Crea el pm_monedero con su hilo y wallet2, y ejecuta `abrir` en el hilo.
template <typename F>
pm_monedero *nacer(int32_t red, pm_transporte_fn transporte, void *ctx, int32_t *codigo, char **error, F abrir) {
    if (error) *error = nullptr;
    if (codigo) *codigo = PM_OK;
    std::unique_ptr<pm_monedero> m(new pm_monedero());
    try {
        m->red = red;
        const auto tipo = tipoRed(red);
        m->transporte->fn = transporte;
        m->transporte->ctx = ctx;
        m->hilo.reset(new Hilo());
        pm_monedero *p = m.get();
        const int32_t r = enHilo(p, [p, tipo, &abrir]() -> int32_t {
            {
                std::lock_guard<std::mutex> l(p->mVida);
                p->w.reset(new tools::wallet2(
                    tipo, 1, true, std::unique_ptr<http::http_client_factory>(new FabricaDelegada(p->transporte))));
            }
            p->w->callback(&p->avisos);
            ajustesDeRed(p);
            abrir(*p->w);
            p->cargado = true;
            p->avisos.altura_ = p->w->get_blockchain_current_height();
            return PM_OK;
        });
        if (r != PM_OK) {
            if (codigo) *codigo = r;
            if (error) *error = copiar(m->error.empty() ? std::string("no se pudo abrir") : m->error);
            pm_cerrar(m.release());
            return nullptr;
        }
        return m.release();
    } catch (const std::exception &e) {
        if (codigo) *codigo = PM_ERROR;
        if (error) *error = copiar(std::string(e.what()));
        if (m->hilo) pm_cerrar(m.release());
        return nullptr;
    }
}

}  // namespace

extern "C" {

pm_monedero *pm_crear(const char *ruta, const uint8_t *contrasena, size_t contrasena_largo, int32_t red,
                      uint64_t altura_inicio, const char *idioma, pm_transporte_fn transporte, void *ctx,
                      int32_t *codigo, char **error) {
    const std::string r(ruta ? ruta : "");
    const epee::wipeable_string clave(reinterpret_cast<const char *>(contrasena), contrasena_largo);
    const std::string lengua(idioma && *idioma ? idioma : "English");
    return nacer(red, transporte, ctx, codigo, error, [&](tools::wallet2 &w) {
        // Con 0, generate() estima la altura por la fecha y en stagenet falló
        // en ~20 000 bloques (§13.5); en regtest se saltaría la cadena local.
        if (altura_inicio > 0) w.set_refresh_from_block_height(altura_inicio);
        else if (red == PM_RED_REGTEST) w.set_refresh_from_block_height(1);
        // Sin idioma, get_seed() no da las palabras (§13.4). ANTES de generate():
        // generate() escribe el .keys (con el idioma dentro) y store() solo
        // reescribe la caché, así que puesto después no llegaba al disco y, al
        // reabrir, la semilla ya no salía (fase 4).
        w.set_seed_language(lengua);
        w.generate(r, clave);
        sinFicheroDeDireccion(r);
        w.store();
    });
}

pm_monedero *pm_restaurar(const char *ruta, const uint8_t *contrasena, size_t contrasena_largo, int32_t red,
                          const char *semilla, size_t semilla_largo, uint64_t altura_inicio,
                          pm_transporte_fn transporte, void *ctx, int32_t *codigo, char **error) {
    const std::string r(ruta ? ruta : "");
    const epee::wipeable_string clave(reinterpret_cast<const char *>(contrasena), contrasena_largo);
    const epee::wipeable_string palabras(semilla ? semilla : "", semilla ? semilla_largo : 0);
    return nacer(red, transporte, ctx, codigo, error, [&](tools::wallet2 &w) {
        crypto::secret_key k;
        std::string lengua;
        if (!crypto::ElectrumWords::words_to_bytes(palabras, k, lengua))
            throw std::runtime_error("la semilla no es válida");
        w.set_refresh_from_block_height(altura_inicio > 0 ? altura_inicio : (red == PM_RED_REGTEST ? 1 : 0));
        w.set_seed_language(lengua);  // antes de generate(), como en pm_crear
        w.generate(r, clave, k, true, false);
        sinFicheroDeDireccion(r);
        memwipe(&k, sizeof k);
        w.store();
    });
}

pm_monedero *pm_abrir(const char *ruta, const uint8_t *contrasena, size_t contrasena_largo, int32_t red,
                      pm_transporte_fn transporte, void *ctx, int32_t *codigo, char **error) {
    const std::string r(ruta ? ruta : "");
    const epee::wipeable_string clave(reinterpret_cast<const char *>(contrasena), contrasena_largo);
    return nacer(red, transporte, ctx, codigo, error, [&](tools::wallet2 &w) {
        w.load(r, clave);
        sinFicheroDeDireccion(r);  // el de un monedero creado antes del arreglo
    });
}

int32_t pm_conectar(pm_monedero *m, const char *nodo) {
    const std::string n(nodo ? nodo : "");
    return enHilo(m, [m, &n]() -> int32_t {
        if (m->red == PM_RED_REGTEST && n.rfind("127.0.0.1:", 0) != 0 && n.rfind("localhost:", 0) != 0) {
            m->error = "en regtest solo se habla con 127.0.0.1";
            return PM_ERROR;
        }
        if (n.find("://") != std::string::npos) {  // sin esquemas: siempre http por el transporte
            m->error = "el nodo va como host:puerto";
            return PM_ERROR;
        }
        if (!m->w->init(n, boost::none, "", 0, false, epee::net_utils::ssl_support_t::e_ssl_support_disabled)) {
            m->error = "init del nodo falló";
            return PM_ERROR;
        }
        return PM_OK;
    });
}

uint64_t pm_altura_nodo(pm_monedero *m) {
    uint64_t h = 0;
    enHilo(m, [m, &h]() -> int32_t {
        std::string err;
        h = m->w->get_daemon_blockchain_height(err);
        if (!err.empty()) { h = 0; m->error = err; return PM_SIN_RED; }
        return PM_OK;
    });
    return h;
}

int32_t pm_sincronizar(pm_monedero *m, uint64_t *bloques) {
    return enHilo(m, [m, bloques]() -> int32_t {
        uint64_t traidos = 0;
        bool recibido = false;
        m->w->refresh(false, 0, traidos, recibido);
        if (m->transporte->parado) return PM_PARADO;
        m->avisos.altura_ = m->w->get_blockchain_current_height();
        if (bloques) *bloques = traidos;
        // refresh() no lanza si el nodo no contesta: lo dice la altura.
        std::string err;
        const uint64_t nodo = m->w->get_daemon_blockchain_height(err);
        if (!err.empty() || nodo == 0) { m->error = err.empty() ? "el nodo no contesta" : err; return PM_SIN_RED; }
        m->w->store();
        return PM_OK;
    });
}

uint64_t pm_altura_sincronizada(pm_monedero *m) { return m ? m->avisos.altura_.load() : 0; }

int32_t pm_saldo(pm_monedero *m, uint64_t *total, uint64_t *desbloqueado) {
    return enHilo(m, [m, total, desbloqueado]() -> int32_t {
        if (total) *total = m->w->balance(0, false);
        if (desbloqueado) *desbloqueado = m->w->unlocked_balance(0, false);
        return PM_OK;
    });
}

char *pm_direccion(pm_monedero *m) {
    std::string s;
    if (enHilo(m, [m, &s]() -> int32_t { s = m->w->get_address_as_str(); return PM_OK; }) != PM_OK) return nullptr;
    return copiar(s);
}

char *pm_subdireccion_nueva(pm_monedero *m, const char *etiqueta, uint32_t *indice) {
    const std::string e(etiqueta ? etiqueta : "");
    std::string s;
    if (enHilo(m, [m, &e, &s, indice]() -> int32_t {
            m->w->add_subaddress(0, e);
            const uint32_t i = static_cast<uint32_t>(m->w->get_num_subaddresses(0) - 1);
            s = m->w->get_subaddress_as_str({0, i});
            if (indice) *indice = i;
            m->w->store();  // una subdirección dada no se puede perder
            return PM_OK;
        }) != PM_OK)
        return nullptr;
    return copiar(s);
}

char *pm_subdirecciones(pm_monedero *m) {
    std::ostringstream o;
    if (enHilo(m, [m, &o]() -> int32_t {
            // Desde la 1: la 0 es la principal. wallet2 las guarda en su fichero, así que
            // viajan con la copia y la mudanza; de una semilla solo vuelven las que recibieron.
            const size_t n = m->w->get_num_subaddresses(0);
            for (uint32_t i = 1; i < n; i++) {
                const cryptonote::subaddress_index s{0, i};
                o << i << '\t' << m->w->get_subaddress_as_str(s) << '\t'
                  << epee::string_tools::buff_to_hex_nodelimer(m->w->get_subaddress_label(s)) << '\n';
            }
            return PM_OK;
        }) != PM_OK)
        return nullptr;
    return copiar(o.str());
}

char *pm_semilla(pm_monedero *m) {
    // Fuera de la fila del hilo dueño: en ella esperaba a que terminara la sincronización
    // (75 s medidos en la app, y por Tor pueden ser minutos). Es seguro: get_seed es const,
    // y con el wallet2 en `unattended` (ver nacer) las claves no se cifran ni se descifran
    // en memoria, así que nada las cambia durante un refresco. mVida impide que lo destruyan.
    epee::wipeable_string s;
    bool ok = false;
    try {
        std::lock_guard<std::mutex> l(m->mVida);
        ok = m->w && m->w->get_seed(s);
    } catch (...) {
        ok = false;
    }
    if (!ok) {
        // `error` es del hilo dueño: se escribe desde su fila.
        enHilo(m, [m]() -> int32_t { m->error = "get_seed no dio la semilla"; return PM_ERROR; });
        return nullptr;
    }
    return copiar(s);
}

uint64_t pm_altura_inicio(pm_monedero *m) {
    uint64_t h = 0;
    enHilo(m, [m, &h]() -> int32_t { h = m->w->get_refresh_from_block_height(); return PM_OK; });
    return h;
}

char *pm_historial(pm_monedero *m) {
    std::ostringstream o;
    if (enHilo(m, [m, &o]() -> int32_t {
            const uint64_t punta = m->w->get_blockchain_current_height();
            auto conf = [punta](uint64_t h) -> uint64_t { return h && punta > h ? punta - h : 0; };
            bool primero = true;
            // Los destinos de un envío, separados por espacios (en base58 no hay ni
            // comas ni comillas). Solo los sabe el monedero que lo envió: tras
            // restaurar de la semilla, wallet2 no los tiene.
            auto destinos = [m](const std::vector<cryptonote::tx_destination_entry> &ds) {
                std::string r;
                for (const auto &d : ds) {
                    if (!r.empty()) r += ' ';
                    r += d.original.empty() ? d.address(m->w->nettype(), crypto::null_hash) : d.original;
                }
                return r;
            };
            auto una = [&](const crypto::hash &id, const char *sentido, uint64_t importe, uint64_t comision,
                           uint64_t altura, uint64_t fecha, bool pendiente, bool fallida, uint32_t sub,
                           const std::string &destino) {
                // La nota, en hexadecimal: la escribe la persona y puede llevar cualquier cosa.
                const std::string nota = m->w->get_tx_note(id);
                o << (primero ? "" : ",") << "{\"txid\":\"" << epee::string_tools::pod_to_hex(id)
                  << "\",\"sentido\":\"" << sentido << "\",\"importe\":" << importe << ",\"comision\":" << comision
                  << ",\"altura\":" << altura << ",\"fecha\":" << fecha << ",\"pendiente\":"
                  << (pendiente ? "true" : "false") << ",\"fallida\":" << (fallida ? "true" : "false")
                  << ",\"subdireccion\":" << sub << ",\"confirmaciones\":" << conf(altura)
                  << ",\"destino\":\"" << destino << "\",\"nota\":\""
                  << epee::string_tools::buff_to_hex_nodelimer(nota) << "\"}";
                primero = false;
            };
            o << "[";
            std::list<std::pair<crypto::hash, tools::wallet2::payment_details>> entra;
            m->w->get_payments(entra, 0, (uint64_t)-1, boost::optional<uint32_t>(0u));
            for (const auto &p : entra)
                una(p.second.m_tx_hash, "entra", p.second.m_amount, p.second.m_fee, p.second.m_block_height,
                    p.second.m_timestamp, false, false, p.second.m_subaddr_index.minor, std::string());
            std::list<std::pair<crypto::hash, tools::wallet2::pool_payment_details>> entraPool;
            m->w->get_unconfirmed_payments(entraPool, boost::optional<uint32_t>(0u));
            for (const auto &p : entraPool)
                una(p.second.m_pd.m_tx_hash, "entra", p.second.m_pd.m_amount, p.second.m_pd.m_fee, 0,
                    p.second.m_pd.m_timestamp, true, false, p.second.m_pd.m_subaddr_index.minor, std::string());
            std::list<std::pair<crypto::hash, tools::wallet2::confirmed_transfer_details>> sale;
            m->w->get_payments_out(sale, 0, (uint64_t)-1, boost::optional<uint32_t>(0u));
            for (const auto &p : sale) {
                const auto &d = p.second;
                const uint64_t comision = d.m_amount_in - d.m_amount_out;
                const uint64_t cambio = d.m_change == (uint64_t)-1 ? 0 : d.m_change;
                una(p.first, "sale", d.m_amount_in - cambio - comision, comision, d.m_block_height, d.m_timestamp,
                    false, false, 0, destinos(d.m_dests));
            }
            std::list<std::pair<crypto::hash, tools::wallet2::unconfirmed_transfer_details>> saleUc;
            m->w->get_unconfirmed_payments_out(saleUc, boost::optional<uint32_t>(0u));
            for (const auto &p : saleUc) {
                const auto &d = p.second;
                const uint64_t comision = d.m_amount_in - d.m_amount_out;
                una(p.first, "sale", d.m_amount_in - d.m_change - comision, comision, 0, d.m_timestamp,
                    d.m_state != tools::wallet2::unconfirmed_transfer_details::failed,
                    d.m_state == tools::wallet2::unconfirmed_transfer_details::failed, 0, destinos(d.m_dests));
            }
            o << "]";
            return PM_OK;
        }) != PM_OK)
        return nullptr;
    return copiar(o.str());
}

char *pm_clave_tx(pm_monedero *m, const char *txid) {
    const std::string id(txid ? txid : "");
    std::string clave;
    if (enHilo(m, [m, &id, &clave]() -> int32_t {
            crypto::hash h;
            if (!epee::string_tools::hex_to_pod(id, h)) { m->error = "txid no válido"; return PM_ERROR; }
            crypto::secret_key k;
            std::vector<crypto::secret_key> adicionales;
            if (!m->w->get_tx_key_cached(h, k, adicionales)) { m->error = "sin clave para esa transacción"; return PM_ERROR; }
            clave = hex(k);
            for (const auto &a : adicionales) clave += hex(a);
            memwipe(&k, sizeof k);
            if (!adicionales.empty()) memwipe(adicionales.data(), adicionales.size() * sizeof(crypto::secret_key));
            return PM_OK;
        }) != PM_OK)
        return nullptr;
    char *r = copiar(clave);
    if (!clave.empty()) memwipe(&clave[0], clave.size());
    return r;
}

int32_t pm_poner_nota(pm_monedero *m, const char *txid, const char *nota) {
    const std::string id(txid ? txid : ""), n(nota ? nota : "");
    return enHilo(m, [m, &id, &n]() -> int32_t {
        crypto::hash h;
        if (!epee::string_tools::hex_to_pod(id, h)) { m->error = "txid no válido"; return PM_ERROR; }
        if (n.size() > TOPE_NOTA) { m->error = "nota demasiado larga"; return PM_ERROR; }
        m->w->set_tx_note(h, n);
        m->w->store();  // una nota escrita no se puede perder si el proceso muere
        return PM_OK;
    });
}

int32_t pm_preparar_envio(pm_monedero *m, const char *direccion, uint64_t importe, uint32_t prioridad,
                          uint64_t *comision) {
    const std::string dir(direccion ? direccion : "");
    return enHilo(m, [m, &dir, importe, prioridad, comision]() -> int32_t {
        m->preparado.clear();
        m->preparadoDireccion.clear();
        m->preparadoImporte = 0;
        cryptonote::address_parse_info info;
        if (!cryptonote::get_account_address_from_str(info, m->w->nettype(), dir) || info.has_payment_id) {
            m->error = "dirección no válida para esta red";
            return PM_DIRECCION;
        }
        if (importe == 0) { m->error = "importe cero"; return PM_ERROR; }
        cryptonote::tx_destination_entry d(importe, info.address, info.is_subaddress);
        // Anillo de 16 (15 señuelos), el de la red hoy.
        auto ptx = m->w->create_transactions_2({d}, 15, m->w->adjust_priority(prioridad), {}, 0, {});
        if (ptx.empty()) { m->error = "no se construyó ninguna transacción"; return PM_ERROR; }
        // wallet2 usa tal cual las cuatro tarifas por byte que da el nodo
        // (get_fee_estimate, escala de 2021) y la máscara con la que redondea: un
        // nodo que miente puede pedir lo que quiera (§19). Se mira lo que sale
        // por byte contra el tope de la prioridad efectiva.
        const uint64_t tope = topePorByte(m->red, m->w->adjust_priority(prioridad));
        uint64_t c = 0;
        for (const auto &p : ptx) {
            const uint64_t peso = cryptonote::get_transaction_weight(p.tx);
            if (tope && peso && p.fee / peso > tope) {
                m->error = "el nodo pide una comisión por encima del tope";
                return PM_COMISION;
            }
            c += p.fee;
        }
        if (comision) *comision = c;
        m->preparado = std::move(ptx);
        m->preparadoDireccion = dir;
        m->preparadoImporte = importe;
        return PM_OK;
    });
}

int32_t pm_confirmar_envio(pm_monedero *m, const char *direccion, uint64_t importe, char **txid,
                           char **clave_tx) {
    const std::string dir(direccion ? direccion : "");
    std::string id, clave;
    const int32_t r = enHilo(m, [m, &dir, importe, &id, &clave]() -> int32_t {
        if (m->preparado.empty() || m->preparadoDireccion != dir || m->preparadoImporte != importe) {
            m->error = "no hay un envío preparado para ese destino e importe";
            return PM_NO_PREPARADO;
        }
        // Se consume ANTES de emitir: pase lo que pase, no se puede emitir dos
        // veces lo mismo tocando dos veces (persona impaciente, §6).
        auto ptx = std::move(m->preparado);
        m->preparado.clear();
        m->preparadoDireccion.clear();
        m->preparadoImporte = 0;
        m->w->commit_tx(ptx);
        m->w->store();
        const auto &p = ptx.front();
        id = epee::string_tools::pod_to_hex(cryptonote::get_transaction_hash(p.tx));
        // Como la RPC del monedero: la clave y después las adicionales (las
        // hay al pagar a una subdirección).
        clave = hex(p.tx_key);
        for (const auto &k : p.additional_tx_keys) clave += hex(k);
        return PM_OK;
    });
    if (r == PM_OK) {
        if (txid) *txid = copiar(id);
        if (clave_tx) *clave_tx = copiar(clave);
    }
    if (!clave.empty()) memwipe(&clave[0], clave.size());
    return r;
}

int32_t pm_comprobar_pago(pm_monedero *m, const char *txid, const char *clave_tx, const char *direccion,
                          uint64_t *recibido, int32_t *en_pool, uint64_t *confirmaciones) {
    const std::string id(txid ? txid : ""), clave(clave_tx ? clave_tx : ""), dir(direccion ? direccion : "");
    return enHilo(m, [&]() -> int32_t {
        crypto::hash h;
        if (!epee::string_tools::hex_to_pod(id, h)) { m->error = "txid no válido"; return PM_ERROR; }
        if (clave.size() < 64 || clave.size() % 64 != 0) { m->error = "clave de transacción no válida"; return PM_ERROR; }
        crypto::secret_key k;
        std::vector<crypto::secret_key> adicionales;
        if (!epee::string_tools::hex_to_pod(clave.substr(0, 64), k)) { m->error = "clave de transacción no válida"; return PM_ERROR; }
        for (size_t i = 64; i < clave.size(); i += 64) {
            crypto::secret_key a;
            if (!epee::string_tools::hex_to_pod(clave.substr(i, 64), a)) { m->error = "clave adicional no válida"; return PM_ERROR; }
            adicionales.push_back(a);
        }
        cryptonote::address_parse_info info;
        if (!cryptonote::get_account_address_from_str(info, m->w->nettype(), dir)) {
            m->error = "dirección no válida para esta red";
            return PM_DIRECCION;
        }
        uint64_t rec = 0, conf = 0;
        bool pool = false;
        m->w->check_tx_key(h, k, adicionales, info.address, rec, pool, conf);
        memwipe(&k, sizeof k);
        if (!adicionales.empty()) memwipe(adicionales.data(), adicionales.size() * sizeof(crypto::secret_key));
        if (recibido) *recibido = rec;
        if (en_pool) *en_pool = pool ? 1 : 0;
        if (confirmaciones) *confirmaciones = conf;
        return PM_OK;
    });
}

int32_t pm_validar_direccion(int32_t red, const char *direccion) {
    try {
        cryptonote::address_parse_info info;
        if (!direccion || !cryptonote::get_account_address_from_str(info, tipoRed(red), direccion)) return 0;
        if (info.has_payment_id) return 3;
        return info.is_subaddress ? 2 : 1;
    } catch (...) {
        return 0;
    }
}

int32_t pm_guardar(pm_monedero *m) {
    return enHilo(m, [m]() -> int32_t { m->w->store(); return PM_OK; });
}

void pm_parar(pm_monedero *m) {
    if (!m) return;
    m->transporte->parado = true;
    // wallet2::shutdown(): atómicos y el shutdown del cliente; seguro desde
    // otro hilo. Puede no existir aún si el monedero se está creando.
    std::lock_guard<std::mutex> l(m->mVida);
    if (m->w) m->w->shutdown();
}

void pm_cerrar(pm_monedero *m) {
    if (!m) return;
    if (m->hilo) {
        try {
            m->hilo->ejecutar([m]() -> int {
                try {
                    if (m->w) {
                        m->w->callback(nullptr);
                        if (m->cargado) m->w->store();
                    }
                } catch (...) {
                }
                m->preparado.clear();
                std::lock_guard<std::mutex> l(m->mVida);
                m->w.reset();
                return 0;
            });
        } catch (...) {
        }
        m->hilo->terminar();
    }
    delete m;
}

const char *pm_error(pm_monedero *m) { return m ? m->error.c_str() : "sin monedero"; }

void pm_liberar(char *cadena) {
    if (!cadena) return;
    memwipe(cadena, std::strlen(cadena));
    std::free(cadena);
}

const char *pm_version(void) { return "v0.18.5.4 85f036ba / privchat 1"; }

}  // extern "C"
