//! La camara del escritorio (docs/diseno-camara-escritorio.md).
//!
//! Cinco metodos y nada mas: enumerar, abrir, medir, entregar un cuadro,
//! cerrar. **Esta caja no abre ficheros, ni sockets, ni microfonos**, y no
//! tiene en su arbol ninguna dependencia que hable por red. Esa pequenez es
//! la defensa: una biblioteca que solo puede hacer una cosa no puede ser
//! enganada para hacer la otra.
//!
//! Va aparte de `privchat_arti` a proposito (decision 2 del diseno): quien
//! nunca abre la camara no carga este codigo en su proceso. Y **no se compila
//! para Android**, donde la camara es CameraX (decision 3).
//!
//! ## Por que hay un hilo por camara
//!
//! La `Camera` de nokhwa **no es `Send`**: no puede vivir en un mapa global ni
//! cruzar de hilo. Asi que no cruza: nace, captura y muere en un hilo suyo, y
//! lo unico que sale de ahi es el cuadro crudo, que si es `Send`. La ventaja
//! no es solo legal: convertir MJPEG a RGB se hace **cuando alguien pide un
//! cuadro**, no treinta veces por segundo contra nadie.

use jni::objects::{JByteArray, JClass, JObjectArray, JString};
use jni::sys::{jint, jlong, jobjectArray};
use jni::JNIEnv;
use nokhwa::buffer::Buffer;
use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType,
    Resolution,
};
use nokhwa::{query, Camera};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

/// 1280x720: de sobra para leer un QR y para una foto de perfil, y lejos de
/// los 8 MP que da una webcam moderna, que serian 24 MB por cuadro y una
/// conversion inutil (decision 7).
const ANCHO_PEDIDO: u32 = 1280;
const ALTO_PEDIDO: u32 = 720;
const FPS_PEDIDOS: u32 = 30;

/// Lo que se espera a que la camara abra antes de rendirse. Una webcam USB
/// tarda un segundo largo en arrancar; diez es generoso y evita que la ventana
/// se quede colgada para siempre si el dispositivo no responde.
const ESPERA_APERTURA: Duration = Duration::from_secs(10);

/// Fallos seguidos de captura tras los que se da la camara por perdida. A
/// 100 ms por intento son unos cinco segundos: una webcam parpadea, pero no
/// cinco segundos seguidos. Sin esto, desenchufarla dejaba el visor congelado
/// para siempre --sin decir nada-- y el hilo girando hasta cerrar el programa.
const FALLOS_PARA_RENDIRSE: u32 = 50;

/// Lo que `cerrar` espera a que el hilo termine antes de soltarlo. `join()` no
/// tiene version con plazo: si la llamada nativa que tiene dentro no vuelve,
/// esperarla sin limite colgaria la ventana al cerrar el dialogo.
const ESPERA_CIERRE: Duration = Duration::from_secs(2);

// Codigos de `abrir`. Negativos, y no un 0 para todo, porque la pantalla tiene
// que poder decir «Windows no te deja» en vez de «no se pudo».
/// No hay ninguna camara con ese indice.
const ERR_SIN_CAMARA: jlong = -1;
/// La hay, pero no se abre: permiso denegado, o la tiene otro programa.
const ERR_NO_SE_ABRE: jlong = -2;
/// Se abrio y no arranca el flujo de video.
const ERR_SIN_FLUJO: jlong = -3;

// Codigos de `cuadro`. El 0 NO es error: es «todavia no hay uno nuevo».
const ERR_HANDLE: jint = -1;
const ERR_DESTINO_CORTO: jint = -2;
const ERR_CERRADA: jint = -3;
const ERR_CONVERSION: jint = -4;

/// Lo que comparten el hilo de captura y quien pide cuadros. Todo lo de aqui
/// es `Send + Sync`; la `Camera`, que no lo es, se queda dentro del hilo.
struct Compartido {
    /// La resolucion REAL, que casi nunca es la pedida. La publica el hilo de
    /// captura en cuanto la camara abre, y a partir de ahi no cambia.
    ancho: AtomicU32,
    alto: AtomicU32,
    /// El ultimo cuadro **crudo**. Se toma (no se copia) al leerlo: si nadie
    /// pide, se descarta solo; si alguien pide dos veces seguidas mas rapido
    /// que la camara, la segunda dice «todavia no».
    ultimo: Mutex<Option<Buffer>>,
    /// El destino de la conversion, reutilizado: a 15 cuadros por segundo,
    /// reservar uno nuevo cada vez serian ~40 MB/s de basura (decision 6).
    rgb: Mutex<Vec<u8>>,
    vivo: AtomicBool,
    /// Lo pone el hilo de captura justo antes de irse. `cerrar` lo espera un
    /// rato en vez de hacer un `join()` que podria no volver nunca.
    terminado: AtomicBool,
}

/// Una camara abierta: lo compartido y el hilo que la atiende.
struct Abierta {
    compartido: Arc<Compartido>,
    hilo: Mutex<Option<JoinHandle<()>>>,
}

/// El mismo registro que la frontera de arti (diseno-frontera-nativa.md,
/// decision 1): lo que Kotlin guarda **no es un puntero**, es un identificador
/// de un contador que solo sube, y la propiedad vive aqui. Asi una llamada con
/// un identificador ya cerrado no puede tocar memoria liberada ni, peor, la
/// camara de otro.
struct Registro {
    mapa: Mutex<HashMap<u64, Arc<Abierta>>>,
    siguiente: AtomicU64,
}

static CAMARAS: OnceLock<Registro> = OnceLock::new();

fn camaras() -> &'static Registro {
    CAMARAS.get_or_init(|| Registro {
        mapa: Mutex::new(HashMap::new()),
        siguiente: AtomicU64::new(1),
    })
}

/// Un cerrojo envenenado no invalida lo que protege: aqui dentro solo hay un
/// `HashMap` de `Arc`, un `Vec` y un cuadro. Con `expect`, un panico
/// convertiria «un cuadro salio mal» en «esta camara no da un cuadro jamas».
fn sin_envenenar<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn registrar(a: Abierta) -> jlong {
    let r = camaras();
    let id = r.siguiente.fetch_add(1, Ordering::Relaxed);
    sin_envenenar(&r.mapa).insert(id, Arc::new(a));
    id as jlong
}

/// Un `Arc` clonado **bajo el cerrojo**: mientras quien llama lo tenga, la
/// camara no puede cerrarse bajo sus pies.
fn obtener(handle: jlong) -> Option<Arc<Abierta>> {
    if handle <= 0 {
        return None;
    }
    sin_envenenar(&camaras().mapa).get(&(handle as u64)).map(Arc::clone)
}

/// Se saca del registro y se devuelve para soltarlo **fuera** del cerrojo: al
/// cerrar hay que esperar al hilo de captura, y hacerlo con el cerrojo del
/// mapa tomado dejaria clavado a todo el que quiera otro cuadro.
fn olvidar(handle: jlong) -> Option<Arc<Abierta>> {
    if handle <= 0 {
        return None;
    }
    sin_envenenar(&camaras().mapa).remove(&(handle as u64))
}

/// Un panico en la frontera no puede cruzar a la JVM: se convierte en el
/// codigo de error que quien llama ya sabe tratar.
fn atrapar<T>(fallback: T, cuerpo: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(cuerpo)).unwrap_or(fallback)
}

/// Si `/dev/video<n>` da imagen. En Linux una webcam UVC crea dos nodos con
/// el mismo nombre: el de imagen y otro de metadatos, que no se puede abrir
/// como camara. nokhwa los lista los dos y el de metadatos sale el primero:
/// la app abria ese y la camara quedaba en negro, se eligiera la que se
/// eligiera (ASUS TUF del 08-12, docs/diseno-privchat-live.md L45). Se
/// pregunta al nodo con VIDIOC_QUERYCAP; `ioctl` sale de la libc ya cargada,
/// con libloading, como GStreamer en h264_gst.rs: sin dependencias nuevas.
/// Si no se puede preguntar (permisos, otra libc), el nodo se queda en la
/// lista: mejor uno de mas que esconder la camara buena.
#[cfg(target_os = "linux")]
fn da_imagen(n: u32) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    const VIDIOC_QUERYCAP: u64 = 0x8068_5600; // _IOR('V', 0, struct v4l2_capability), 104 bytes
    const CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
    const CAP_VIDEO_CAPTURE_MPLANE: u32 = 0x0000_1000;
    const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
    const O_NONBLOCK: i32 = 0o4000;
    type Ioctl = unsafe extern "C" fn(i32, u64, ...) -> i32;
    static IOCTL: OnceLock<Option<Ioctl>> = OnceLock::new();
    let Some(ioctl) = *IOCTL.get_or_init(|| unsafe {
        let lib = libloading::Library::new("libc.so.6").ok()?;
        let f = lib.get::<Ioctl>(b"ioctl\0").ok().map(|s| *s);
        std::mem::forget(lib); // la libc no se descarga nunca
        f
    }) else {
        return true;
    };
    let Ok(f) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NONBLOCK)
        .open(format!("/dev/video{n}"))
    else {
        return true;
    };
    let mut cap = [0u8; 104];
    if unsafe { ioctl(f.as_raw_fd(), VIDIOC_QUERYCAP, cap.as_mut_ptr()) } != 0 {
        return true;
    }
    let u32_en = |i: usize| u32::from_ne_bytes([cap[i], cap[i + 1], cap[i + 2], cap[i + 3]]);
    let capacidades = u32_en(84);
    let del_nodo = if capacidades & CAP_DEVICE_CAPS != 0 { u32_en(88) } else { capacidades };
    del_nodo & (CAP_VIDEO_CAPTURE | CAP_VIDEO_CAPTURE_MPLANE) != 0
}

#[cfg(not(target_os = "linux"))]
fn da_imagen(_n: u32) -> bool {
    true
}

/// Las camaras del equipo, como `"indice\tnombre"`. Vacio no es un error: es
/// un PC sin webcam, y la pantalla ya sabe que decir.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_CamaraNativa_listar<'a>(
    mut env: JNIEnv<'a>,
    _clase: JClass<'a>,
) -> jobjectArray {
    let vacio: jobjectArray = std::ptr::null_mut();
    atrapar(vacio, || {
        let lista: Vec<_> = query(ApiBackend::Auto)
            .unwrap_or_default()
            .into_iter()
            .filter(|info| match info.index() {
                CameraIndex::Index(n) => da_imagen(*n),
                CameraIndex::String(_) => true,
            })
            .collect();
        let Ok(clase) = env.find_class("java/lang/String") else {
            return vacio;
        };
        let Ok(inicial) = env.new_string("") else {
            return vacio;
        };
        let inicial: JString = inicial;
        let Ok(salida) = env.new_object_array(lista.len() as i32, &clase, &inicial) else {
            return vacio;
        };
        let salida: JObjectArray = salida;
        for (i, info) in lista.iter().enumerate() {
            let indice = match info.index() {
                CameraIndex::Index(n) => n.to_string(),
                CameraIndex::String(s) => s.clone(),
            };
            let texto = format!("{indice}\t{}", info.human_name());
            if let Ok(s) = env.new_string(texto) {
                let _ = env.set_object_array_element(&salida, i as i32, s);
            }
        }
        salida.into_raw()
    })
}

/// Abre la camara `indice` y arranca su flujo. Devuelve el identificador
/// (siempre > 0) o uno de los codigos negativos de arriba.
///
/// La `Camera` se construye **dentro** del hilo que la va a usar, y el
/// resultado de abrirla vuelve por un canal: asi quien llama se entera de un
/// «permiso denegado» en el momento, y no dos segundos despues con un cuadro
/// que no llega.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_CamaraNativa_abrir(
    _env: JNIEnv,
    _clase: JClass,
    indice: jint,
) -> jlong {
    atrapar(ERR_NO_SE_ABRE, || {
        if indice < 0 {
            return ERR_SIN_CAMARA;
        }
        let compartido = Arc::new(Compartido {
            ancho: AtomicU32::new(0),
            alto: AtomicU32::new(0),
            ultimo: Mutex::new(None),
            rgb: Mutex::new(Vec::new()),
            vivo: AtomicBool::new(true),
            terminado: AtomicBool::new(false),
        });
        let (aviso, espera) = mpsc::channel::<Result<(), jlong>>();
        let para_el_hilo = Arc::clone(&compartido);
        let hilo = std::thread::Builder::new()
            .name("privchat-camara".to_string())
            .spawn(move || capturar(indice as u32, para_el_hilo, aviso))
            .ok();
        let Some(hilo) = hilo else {
            return ERR_NO_SE_ABRE;
        };
        match espera.recv_timeout(ESPERA_APERTURA) {
            // La resolucion ya la dejo puesta el hilo antes de avisar.
            Ok(Ok(())) => registrar(Abierta { compartido, hilo: Mutex::new(Some(hilo)) }),
            Ok(Err(codigo)) => codigo,
            // Ni abrio ni fallo: se le dice que pare y se suelta. El hilo
            // terminara solo en cuanto la llamada que tenga dentro vuelva.
            Err(_) => {
                compartido.vivo.store(false, Ordering::Relaxed);
                ERR_NO_SE_ABRE
            }
        }
    })
}

/// El hilo de una camara: la abre, avisa de como fue, y captura hasta que le
/// dicen que pare. La `Camera` nace y muere aqui dentro.
fn capturar(indice: u32, compartido: Arc<Compartido>, aviso: mpsc::Sender<Result<(), jlong>>) {
    // **YUYV primero, y MJPEG solo si no hay otra.** No es un capricho de
    // rendimiento: MJPEG obliga a descodificar JPEG, y el descodificador es
    // codigo en C (mozjpeg) alimentado por lo que diga un aparato USB. Toda
    // camara UVC ofrece YUYV, que se convierte con aritmetica y nada mas. Si
    // alguna solo habla MJPEG, se la atiende igual --pero es la excepcion, no
    // el camino de todos los dias.
    let mut cam = None;
    for formato in [FrameFormat::YUYV, FrameFormat::MJPEG] {
        let pedido = RequestedFormat::new::<RgbFormat>(RequestedFormatType::Closest(
            CameraFormat::new(
                Resolution::new(ANCHO_PEDIDO, ALTO_PEDIDO),
                formato,
                FPS_PEDIDOS,
            ),
        ));
        if let Ok(c) = Camera::new(CameraIndex::Index(indice), pedido) {
            cam = Some(c);
            break;
        }
    }
    let Some(mut cam) = cam else {
        let _ = aviso.send(Err(ERR_NO_SE_ABRE));
        return;
    };
    if cam.open_stream().is_err() {
        let _ = aviso.send(Err(ERR_SIN_FLUJO));
        return;
    }
    let res = cam.resolution();
    compartido.ancho.store(res.width(), Ordering::Relaxed);
    compartido.alto.store(res.height(), Ordering::Relaxed);
    *sin_envenenar(&compartido.rgb) =
        vec![0u8; (res.width() as usize) * (res.height() as usize) * 3];
    if aviso.send(Ok(())).is_err() {
        // Nadie espera ya la respuesta: quien abrio se canso. No se captura
        // contra nadie.
        let _ = cam.stop_stream();
        return;
    }
    let mut fallos: u32 = 0;
    while compartido.vivo.load(Ordering::Relaxed) {
        match cam.frame() {
            // Se pisa el anterior a proposito: en un visor, el cuadro de hace
            // medio segundo no le importa a nadie.
            Ok(b) => {
                fallos = 0;
                *sin_envenenar(&compartido.ultimo) = Some(b);
            }
            // Un fallo suelto es una webcam que parpadea; cincuenta seguidos
            // es una que se ha ido. Entonces **se rinde**: marca la camara como
            // muerta para que `cuadro` devuelva ERR_CERRADA y la pantalla pueda
            // decirlo, en vez de quedarse congelada para siempre.
            Err(_) => {
                fallos += 1;
                if fallos >= FALLOS_PARA_RENDIRSE {
                    compartido.vivo.store(false, Ordering::Relaxed);
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let _ = cam.stop_stream();
    compartido.terminado.store(true, Ordering::Relaxed);
}

#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_CamaraNativa_ancho(
    _env: JNIEnv,
    _clase: JClass,
    handle: jlong,
) -> jint {
    atrapar(0, || obtener(handle).map(|a| a.compartido.ancho.load(Ordering::Relaxed) as jint).unwrap_or(0))
}

#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_CamaraNativa_alto(
    _env: JNIEnv,
    _clase: JClass,
    handle: jlong,
) -> jint {
    atrapar(0, || obtener(handle).map(|a| a.compartido.alto.load(Ordering::Relaxed) as jint).unwrap_or(0))
}

/// Un cuadro en RGB24 dentro de `destino`. Devuelve los bytes escritos, **0 si
/// todavia no hay uno nuevo**, o un codigo negativo. No lanza: una webcam que
/// se desenchufa a mitad es un suceso normal, no un error de programa.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_CamaraNativa_cuadro<'a>(
    env: JNIEnv<'a>,
    _clase: JClass<'a>,
    handle: jlong,
    destino: JByteArray<'a>,
) -> jint {
    atrapar(ERR_CERRADA, || {
        let Some(abierta) = obtener(handle) else {
            return ERR_HANDLE;
        };
        let c = &abierta.compartido;
        if !c.vivo.load(Ordering::Relaxed) {
            return ERR_CERRADA;
        }
        let necesario = (c.ancho.load(Ordering::Relaxed) as usize)
            * (c.alto.load(Ordering::Relaxed) as usize)
            * 3;
        let capacidad = env.get_array_length(&destino).unwrap_or(0);
        if (capacidad as usize) < necesario {
            return ERR_DESTINO_CORTO;
        }
        // Se **toma**: asi dos lecturas seguidas mas rapidas que la camara no
        // devuelven dos veces el mismo cuadro convertido dos veces.
        let Some(cuadro) = sin_envenenar(&c.ultimo).take() else {
            return 0;
        };
        let mut rgb = sin_envenenar(&c.rgb);
        if rgb.len() != necesario {
            rgb.resize(necesario, 0);
        }
        if cuadro.decode_image_to_buffer::<RgbFormat>(&mut rgb).is_err() {
            return ERR_CONVERSION;
        }
        // `set_byte_array_region` copia de aqui al array que ya existe en la
        // JVM; no se reserva nada nuevo en ninguno de los dos lados.
        let firmados = unsafe { std::slice::from_raw_parts(rgb.as_ptr() as *const i8, necesario) };
        match env.set_byte_array_region(&destino, 0, firmados) {
            Ok(()) => necesario as jint,
            Err(_) => ERR_CONVERSION,
        }
    })
}

/// Cierra y apaga el piloto. Llamarla dos veces no hace nada la segunda.
///
/// Espera al hilo de captura: el piloto de la webcam tiene que apagarse
/// **cuando el programa dice que la ha cerrado**, no un segundo despues.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_CamaraNativa_cerrar(
    _env: JNIEnv,
    _clase: JClass,
    handle: jlong,
) {
    atrapar((), || {
        if let Some(abierta) = olvidar(handle) {
            abierta.compartido.vivo.store(false, Ordering::Relaxed);
            // Se espera **con plazo**: `join()` no lo tiene, y si la llamada
            // nativa que el hilo tiene dentro no vuelve, quien cierra el
            // dialogo se quedaria colgado. Pasado el plazo se suelta y el hilo
            // termina solo en cuanto pueda; ya no tiene el identificador y
            // nadie le va a pedir nada.
            let limite = std::time::Instant::now() + ESPERA_CIERRE;
            while !abierta.compartido.terminado.load(Ordering::Relaxed) {
                if std::time::Instant::now() >= limite {
                    log_cierre_lento();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if let Some(h) = sin_envenenar(&abierta.hilo).take() {
                let _ = h.join();
            }
        }
    })
}

/// Un cierre que se pasa del plazo es raro y conviene que quede constancia,
/// pero esta caja no tiene `log`: se escribe a la salida de error, que en el
/// escritorio va al mismo sitio que el resto.
fn log_cierre_lento() {
    eprintln!("privchat_camara: la camara no cerro en {ESPERA_CIERRE:?}; se suelta el hilo");
}

#[cfg(test)]
mod pruebas {
    use super::*;

    /// Lo que importa del registro, sin camara de por medio: un identificador
    /// no se recicla nunca.
    #[test]
    fn un_identificador_no_se_recicla() {
        let r = camaras();
        let a = r.siguiente.fetch_add(1, Ordering::Relaxed);
        let b = r.siguiente.fetch_add(1, Ordering::Relaxed);
        assert!(b > a, "el contador tiene que subir siempre");
    }

    /// Y que un identificador invalido no resuelve a nada, que es lo que
    /// impide tocar memoria liberada desde Kotlin.
    #[test]
    fn un_handle_invalido_no_resuelve() {
        assert!(obtener(0).is_none());
        assert!(obtener(-7).is_none());
        assert!(olvidar(999_999).is_none());
    }
}

// ---------------- H.264 del sistema (docs/diseno-videollamadas.md §15.7) ----------------
//
// Codificador y decodificador por identificador, como las cámaras. En Windows
// son los de Media Foundation (`h264.rs`); en Linux, los del GStreamer del
// sistema cargado al vuelo (`h264_gst.rs`); en macOS, VideoToolbox
// (`h264_vt.rs`). Donde no hay (un Linux sin GStreamer con H.264) devuelven 0 / null y el escritorio contesta las
// videollamadas solo con voz.

#[cfg(windows)]
mod h264;
#[cfg(target_os = "linux")]
#[path = "h264_gst.rs"]
mod h264;
#[cfg(target_os = "macos")]
#[path = "h264_vt.rs"]
mod h264;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
enum CodecH264 {
    Cod(h264::Codificador),
    Dec(h264::Decodificador),
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
static CODECS: OnceLock<Mutex<HashMap<i64, Arc<Mutex<CodecH264>>>>> = OnceLock::new();
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
static SIGUIENTE_CODEC: AtomicU64 = AtomicU64::new(1);

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn codecs() -> &'static Mutex<HashMap<i64, Arc<Mutex<CodecH264>>>> {
    CODECS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn guardar_codec(c: CodecH264) -> jlong {
    let id = SIGUIENTE_CODEC.fetch_add(1, Ordering::Relaxed) as i64;
    sin_envenenar(codecs()).insert(id, Arc::new(Mutex::new(c)));
    id
}

/// Codificador H.264 (NV12 de [ancho]×[alto] a [fps] y [tasa] bit/s). 0 si no hay.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_H264Nativo_codificadorCrear(
    _env: JNIEnv,
    _clase: JClass,
    ancho: jint,
    alto: jint,
    fps: jint,
    tasa: jint,
) -> jlong {
    atrapar(0, || {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            match h264::Codificador::nuevo(ancho as u32, alto as u32, fps.max(1) as u32, tasa.max(10_000) as u32) {
                Ok(c) => guardar_codec(CodecH264::Cod(c)),
                Err(e) => {
                    eprintln!("[privchat-camara] sin codificador H.264: {e}");
                    0
                }
            }
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (ancho, alto, fps, tasa);
            0
        }
    })
}

/// El codificador de la pantalla compartida (docs/diseno-vista-llamada.md §3.2): como `codificadorCrear` y, en Windows,
/// con el QP acotado entre [qp_min] y [qp_max]. En Linux y macOS, el de siempre.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_H264Nativo_codificadorCrearPantalla(
    _env: JNIEnv,
    _clase: JClass,
    ancho: jint,
    alto: jint,
    fps: jint,
    tasa: jint,
    qp_min: jint,
    qp_max: jint,
) -> jlong {
    atrapar(0, || {
        #[cfg(windows)]
        let c = h264::Codificador::nuevo_pantalla(
            ancho as u32, alto as u32, fps.max(1) as u32, tasa.max(10_000) as u32, qp_min.clamp(0, 51) as u32, qp_max.clamp(0, 51) as u32,
        );
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let c = {
            let _ = (qp_min, qp_max);
            h264::Codificador::nuevo(ancho as u32, alto as u32, fps.max(1) as u32, tasa.max(10_000) as u32)
        };
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            match c {
                Ok(c) => guardar_codec(CodecH264::Cod(c)),
                Err(e) => {
                    eprintln!("[privchat-camara] sin codificador H.264 de pantalla: {e}");
                    0
                }
            }
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (ancho, alto, fps, tasa, qp_min, qp_max);
            0
        }
    })
}

/// Cambia la tasa de un codificador en marcha. false donde no se puede (Linux, macOS) o si el sistema no lo acepta.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_H264Nativo_codificadorTasa(
    _env: JNIEnv,
    _clase: JClass,
    handle: jlong,
    tasa: jint,
) -> jni::sys::jboolean {
    atrapar(0, || {
        #[cfg(windows)]
        {
            let Some(c) = sin_envenenar(codecs()).get(&handle).cloned() else { return 0 };
            let mut c = sin_envenenar(&c);
            let CodecH264::Cod(cod) = &mut *c else { return 0 };
            cod.tasa(tasa.max(10_000) as u32) as jni::sys::jboolean
        }
        #[cfg(not(windows))]
        {
            let _ = (handle, tasa);
            0
        }
    })
}

/// Un fotograma NV12; devuelve `clave(1) | H.264 Annex-B` del primero que salga, o null.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_H264Nativo_codificar<'a>(
    env: JNIEnv<'a>,
    _clase: JClass<'a>,
    handle: jlong,
    nv12: JByteArray<'a>,
    clave: jni::sys::jboolean,
) -> jni::sys::jbyteArray {
    atrapar(std::ptr::null_mut(), || {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            let Some(c) = sin_envenenar(codecs()).get(&handle).cloned() else { return std::ptr::null_mut() };
            let Ok(datos) = env.convert_byte_array(&nv12) else { return std::ptr::null_mut() };
            let mut c = sin_envenenar(&c);
            let CodecH264::Cod(cod) = &mut *c else { return std::ptr::null_mut() };
            match cod.codificar(&datos, clave != 0) {
                Ok(salida) => {
                    let mut v = Vec::new();
                    let mut es_clave = false;
                    for (d, k) in salida {
                        es_clave |= k;
                        v.extend_from_slice(&d);
                    }
                    if v.is_empty() {
                        return std::ptr::null_mut();
                    }
                    v.insert(0, es_clave as u8);
                    env.byte_array_from_slice(&v).map(|a| a.into_raw()).unwrap_or(std::ptr::null_mut())
                }
                Err(_) => std::ptr::null_mut(),
            }
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (env, handle, nv12, clave);
            std::ptr::null_mut()
        }
    })
}

/// Decodificador H.264. 0 si no hay.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_H264Nativo_decodificadorCrear(_env: JNIEnv, _clase: JClass) -> jlong {
    atrapar(0, || {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            match h264::Decodificador::nuevo() {
                Ok(d) => guardar_codec(CodecH264::Dec(d)),
                Err(e) => {
                    eprintln!("[privchat-camara] sin decodificador H.264: {e}");
                    0
                }
            }
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            0
        }
    })
}

/// Un fotograma H.264; devuelve `ancho(4) | alto(4) | RGBA` del último que salga, o null.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_H264Nativo_decodificar<'a>(
    env: JNIEnv<'a>,
    _clase: JClass<'a>,
    handle: jlong,
    datos: JByteArray<'a>,
) -> jni::sys::jbyteArray {
    atrapar(std::ptr::null_mut(), || {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            let Some(c) = sin_envenenar(codecs()).get(&handle).cloned() else { return std::ptr::null_mut() };
            let Ok(d) = env.convert_byte_array(&datos) else { return std::ptr::null_mut() };
            let mut c = sin_envenenar(&c);
            let CodecH264::Dec(dec) = &mut *c else { return std::ptr::null_mut() };
            match dec.decodificar(&d) {
                Ok(Some((w, h, rgba))) => {
                    let mut v = Vec::with_capacity(8 + rgba.len());
                    v.extend_from_slice(&w.to_be_bytes());
                    v.extend_from_slice(&h.to_be_bytes());
                    v.extend_from_slice(&rgba);
                    env.byte_array_from_slice(&v).map(|a| a.into_raw()).unwrap_or(std::ptr::null_mut())
                }
                _ => std::ptr::null_mut(),
            }
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (env, handle, datos);
            std::ptr::null_mut()
        }
    })
}

/// Suelta un codificador o decodificador.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_H264Nativo_cerrar(_env: JNIEnv, _clase: JClass, handle: jlong) {
    atrapar((), || {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            sin_envenenar(codecs()).remove(&handle);
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = handle;
        }
    })
}

// ---------------- Reproductor de vídeos con el GStreamer del sistema (L46) ----------------
//
// Solo Linux (`h264_gst.rs`): allí la app no puede tener a la vez el GStreamer
// de JavaFX Media y el del sistema. En Windows y macOS, JavaFX como siempre:
// estas funciones dicen que no hay y devuelven 0 / null.

#[cfg(target_os = "linux")]
static REPRODUCTORES: OnceLock<Mutex<HashMap<i64, Arc<Mutex<h264::Reproductor>>>>> = OnceLock::new();

#[cfg(target_os = "linux")]
fn reproductores() -> &'static Mutex<HashMap<i64, Arc<Mutex<h264::Reproductor>>>> {
    REPRODUCTORES.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(target_os = "linux")]
fn reproductor(handle: jlong) -> Option<Arc<Mutex<h264::Reproductor>>> {
    sin_envenenar(reproductores()).get(&handle).cloned()
}

/// Si los vídeos pueden ir por el GStreamer del sistema.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_ReproductorNativo_disponibleNativo(
    _env: JNIEnv,
    _clase: JClass,
) -> jni::sys::jboolean {
    atrapar(0, || {
        #[cfg(target_os = "linux")]
        {
            h264::reproductor_disponible() as jni::sys::jboolean
        }
        #[cfg(not(target_os = "linux"))]
        {
            0
        }
    })
}

/// Un reproductor en pausa con el vídeo [datos] (en memoria). 0 si no se puede.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_ReproductorNativo_abrir<'a>(
    env: JNIEnv<'a>,
    _clase: JClass<'a>,
    datos: JByteArray<'a>,
) -> jlong {
    atrapar(0, || {
        #[cfg(target_os = "linux")]
        {
            let Ok(d) = env.convert_byte_array(&datos) else { return 0 };
            match h264::Reproductor::nuevo(&d) {
                Ok(r) => {
                    let id = SIGUIENTE_CODEC.fetch_add(1, Ordering::Relaxed) as i64;
                    sin_envenenar(reproductores()).insert(id, Arc::new(Mutex::new(r)));
                    id
                }
                Err(e) => {
                    eprintln!("[privchat-camara] sin reproductor de vídeo: {e}");
                    0
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (env, datos);
            0
        }
    })
}

/// Sonar (true) o pausa (false); si había acabado, vuelve a empezar.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_ReproductorNativo_sonar(
    _env: JNIEnv,
    _clase: JClass,
    handle: jlong,
    si: jni::sys::jboolean,
) {
    atrapar((), || {
        #[cfg(target_os = "linux")]
        if let Some(r) = reproductor(handle) {
            sin_envenenar(&r).sonar(si != 0);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (handle, si);
        }
    })
}

/// `[posición ms, duración ms, acabado 0/1, fallo 0/1]`, o null si el identificador no existe.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_ReproductorNativo_estado<'a>(
    env: JNIEnv<'a>,
    _clase: JClass<'a>,
    handle: jlong,
) -> jni::sys::jlongArray {
    atrapar(std::ptr::null_mut(), || {
        #[cfg(target_os = "linux")]
        {
            let Some(r) = reproductor(handle) else { return std::ptr::null_mut() };
            let (pos, dur, acabado, fallo) = sin_envenenar(&r).estado();
            let v = [pos, dur, acabado as i64, fallo as i64];
            let Ok(a) = env.new_long_array(4) else { return std::ptr::null_mut() };
            if env.set_long_array_region(&a, 0, &v).is_err() {
                return std::ptr::null_mut();
            }
            a.into_raw()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (env, handle);
            std::ptr::null_mut()
        }
    })
}

/// `ancho(4) | alto(4) | RGBA` del fotograma más reciente, o null si no ha salido otro.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_ReproductorNativo_fotograma<'a>(
    env: JNIEnv<'a>,
    _clase: JClass<'a>,
    handle: jlong,
) -> jni::sys::jbyteArray {
    atrapar(std::ptr::null_mut(), || {
        #[cfg(target_os = "linux")]
        {
            let Some(r) = reproductor(handle) else { return std::ptr::null_mut() };
            let Some((w, h, rgba)) = sin_envenenar(&r).fotograma() else { return std::ptr::null_mut() };
            let mut v = Vec::with_capacity(8 + rgba.len());
            v.extend_from_slice(&w.to_be_bytes());
            v.extend_from_slice(&h.to_be_bytes());
            v.extend_from_slice(&rgba);
            env.byte_array_from_slice(&v).map(|a| a.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (env, handle);
            std::ptr::null_mut()
        }
    })
}

/// Para y suelta un reproductor (y su vídeo en memoria).
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_ReproductorNativo_cerrar(_env: JNIEnv, _clase: JClass, handle: jlong) {
    atrapar((), || {
        #[cfg(target_os = "linux")]
        {
            sin_envenenar(reproductores()).remove(&handle);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = handle;
        }
    })
}

/// El cruce entre plataformas (docs/diseno-videollamadas.md §15.7): lo que
/// codifica el H.264 de un sistema lo tiene que pintar el del otro. Se pide a
/// mano, en dos pasos y en dos máquinas:
/// `H264_CRUCE_SALIDA=<dir>` deja 45 fotogramas codificados en `<dir>`, y
/// `H264_CRUCE_ENTRADA=<dir>` descodifica los de `<dir>` y exige casi todos.
#[cfg(all(test, any(windows, target_os = "linux", target_os = "macos")))]
mod pruebas_cruce {
    use super::h264;

    #[test]
    fn cruce_entre_plataformas() {
        if let Ok(dir) = std::env::var("H264_CRUCE_SALIDA") {
            std::fs::create_dir_all(&dir).unwrap();
            let mut c = h264::Codificador::nuevo(320, 240, 15, 140_000).expect("codificador");
            let mut n = 0;
            for k in 0..45u32 {
                let mut nv12 = vec![128u8; 320 * 240 * 3 / 2];
                for (i, b) in nv12[..320 * 240].iter_mut().enumerate() {
                    *b = ((i as u32 % 320 + (i as u32 / 320) + k * 7) % 256) as u8;
                }
                for (d, clave) in c.codificar(&nv12, k == 25).expect("codificar") {
                    std::fs::write(format!("{dir}/{n:03}{}.h264", if clave { "k" } else { "" }), d).unwrap();
                    n += 1;
                }
                std::thread::sleep(std::time::Duration::from_millis(66));
            }
            eprintln!("[cruce] {n} fotogramas en {dir}");
            assert!(n >= 40);
        }
        if let Ok(dir) = std::env::var("H264_CRUCE_ENTRADA") {
            let mut nombres: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).collect();
            nombres.sort();
            let mut d = h264::Decodificador::nuevo().expect("decodificador");
            let mut pintados = 0;
            for p in &nombres {
                let r = d.decodificar(&std::fs::read(p).unwrap());
                if std::env::var("H264_TRAZA").is_ok() {
                    eprintln!("{:?} -> {}", p.file_name().unwrap(), match &r { Ok(Some(_)) => "imagen".to_string(), Ok(None) => "nada".to_string(), Err(e) => format!("error {e:?}") });
                }
                if let Ok(Some((w, h, rgba))) = r {
                    assert_eq!((w, h), (320, 240));
                    assert_eq!(rgba.len(), 320 * 240 * 4);
                    pintados += 1;
                }
            }
            eprintln!("[cruce] pintados {pintados} de {}", nombres.len());
            assert!(pintados + 3 >= nombres.len(), "pintados {pintados} de {}", nombres.len());
        }
    }
}

// ---------------- Ventanas del sistema (docs/diseno-vista-llamada.md §3.4, F-D) ----------------
//
// «Compartir pantalla → Ventanas»: la lista de ventanas (con título y tamaño) y la imagen de una. En Windows,
// `ventanas_win.rs`; en Linux con X11, `ventanas_x11.rs`; en macOS, nada («No disponible»).

#[cfg(windows)]
#[path = "ventanas_win.rs"]
mod ventanas;
#[cfg(target_os = "linux")]
#[path = "ventanas_x11.rs"]
mod ventanas;

/// Las ventanas que se pueden compartir: una por línea, `id \t ancho \t alto \t minimizada(0/1) \t título`. Vacío donde
/// no se puede.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_VentanasNativo_listar<'a>(env: JNIEnv<'a>, _clase: JClass<'a>) -> jni::sys::jstring {
    atrapar(std::ptr::null_mut(), || {
        #[cfg(any(windows, target_os = "linux"))]
        let texto: String = ventanas::listar()
            .into_iter()
            .map(|v| {
                let t: String = v.titulo.chars().map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c }).collect();
                format!("{}\t{}\t{}\t{}\t{}", v.id, v.ancho, v.alto, v.minimizada as u8, t)
            })
            .collect::<Vec<_>>()
            .join("\n");
        #[cfg(not(any(windows, target_os = "linux")))]
        let texto = String::new();
        env.new_string(texto).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    })
}

/// La imagen de la ventana [id]: `ancho(4) | alto(4) | BGRA` de arriba abajo, o null (no existe, minimizada, o aquí no se
/// puede).
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_VentanasNativo_capturar<'a>(
    env: JNIEnv<'a>,
    _clase: JClass<'a>,
    id: jlong,
) -> jni::sys::jbyteArray {
    atrapar(std::ptr::null_mut(), || {
        #[cfg(any(windows, target_os = "linux"))]
        {
            let Some((w, h, px)) = ventanas::capturar(id) else { return std::ptr::null_mut() };
            let mut v = Vec::with_capacity(8 + px.len());
            v.extend_from_slice(&w.to_be_bytes());
            v.extend_from_slice(&h.to_be_bytes());
            v.extend_from_slice(&px);
            env.byte_array_from_slice(&v).map(|a| a.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = (env, id);
            std::ptr::null_mut()
        }
    })
}

// ---------------- «Compartir» de Windows (docs/diseno-diario-notas.md, J33) ----------------

#[cfg(windows)]
mod compartir_win;

/// Lo que otra app compartió con PrivChat, o null si a este proceso no lo lanzó «Compartir» (o no es Windows). Líneas
/// `clave \t valor`: `T` el título, `X` el texto (los saltos de línea como `\n` escapado), `F` la ruta de un fichero y
/// `S` cuántos elementos no tenían ruta. Solo contesta la primera vez que se le pregunta.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_CompartirNativo_recibir<'a>(env: JNIEnv<'a>, _clase: JClass<'a>) -> jni::sys::jstring {
    atrapar(std::ptr::null_mut(), || {
        #[cfg(windows)]
        {
            let Some(c) = compartir_win::recibir() else { return std::ptr::null_mut() };
            let escapar = |s: &str| s.replace('\\', "\\\\").replace('\r', "").replace('\n', "\\n").replace('\t', " ");
            let mut lineas = vec![format!("T\t{}", escapar(&c.titulo)), format!("X\t{}", escapar(&c.texto)), format!("S\t{}", c.sin_ruta)];
            lineas.extend(c.ficheros.iter().map(|f| format!("F\t{}", f.replace(['\n', '\r', '\t'], " "))));
            env.new_string(lineas.join("\n")).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        #[cfg(not(windows))]
        {
            let _ = env;
            std::ptr::null_mut()
        }
    })
}

/// Le dice a Windows que lo compartido ya está atendido (guardado o cancelado).
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_privchat_escritorio_CompartirNativo_terminar<'a>(_env: JNIEnv<'a>, _clase: JClass<'a>) {
    atrapar((), || {
        #[cfg(windows)]
        compartir_win::terminar();
    })
}
