// Las ventanas del sistema para «Compartir pantalla → Ventanas» (docs/diseno-vista-llamada.md §3.4, F-D), en Linux con
// X11. `libX11` (y `libXcomposite`, si está) se cargan al vuelo con `libloading`, como el GStreamer de `h264_gst.rs`:
// sin crates nuevos y sin enlazar nada (quien no tenga X11 sigue con «Pantallas» y «Zona»). En Wayland no se llega aquí.
//
// - Lista: `_NET_CLIENT_LIST` del gestor de ventanas, con su título (`_NET_WM_NAME`, si no `WM_NAME`), sin las de este
//   proceso (`_NET_WM_PID`) ni las que no son ventanas normales; minimizada si `_NET_WM_STATE_HIDDEN`.
// - Imagen: con XComposite, la de la ventana aunque esté tapada; sin él, lo que se ve de ella.
//
// Los errores de X (una ventana que se cierra mientras se mira) no deben tumbar el proceso: durante cada llamada se pone
// un manejador que solo los anota, y se devuelve el que había. Se abre una conexión propia por llamada.

use libloading::Library;
use std::ffi::{c_char, c_int, c_long, c_uchar, c_uint, c_ulong, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;
type ManejadorError = Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>;

#[repr(C)]
struct XWindowAttributes {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    depth: c_int,
    visual: *mut c_void,
    root: Window,
    class: c_int,
    bit_gravity: c_int,
    win_gravity: c_int,
    backing_store: c_int,
    backing_planes: c_ulong,
    backing_pixel: c_ulong,
    save_under: c_int,
    colormap: c_ulong,
    map_installed: c_int,
    map_state: c_int,
    all_event_masks: c_long,
    your_event_mask: c_long,
    do_not_propagate_mask: c_long,
    override_redirect: c_int,
    screen: *mut c_void,
}

#[repr(C)]
struct XImageFuncs {
    create_image: *mut c_void,
    destroy_image: Option<unsafe extern "C" fn(*mut XImage) -> c_int>,
    get_pixel: *mut c_void,
    put_pixel: *mut c_void,
    sub_image: *mut c_void,
    add_pixel: *mut c_void,
}

#[repr(C)]
struct XImage {
    width: c_int,
    height: c_int,
    xoffset: c_int,
    format: c_int,
    data: *mut c_char,
    byte_order: c_int,
    bitmap_unit: c_int,
    bitmap_bit_order: c_int,
    bitmap_pad: c_int,
    depth: c_int,
    bytes_per_line: c_int,
    bits_per_pixel: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    obdata: *mut c_char,
    f: XImageFuncs,
}

struct X11 {
    _lib: Library,
    _comp: Option<Library>,
    abrir: unsafe extern "C" fn(*const c_char) -> *mut Display,
    cerrar: unsafe extern "C" fn(*mut Display) -> c_int,
    raiz: unsafe extern "C" fn(*mut Display) -> Window,
    atomo: unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> Atom,
    propiedad: unsafe extern "C" fn(*mut Display, Window, Atom, c_long, c_long, c_int, Atom, *mut Atom, *mut c_int, *mut c_ulong, *mut c_ulong, *mut *mut c_uchar) -> c_int,
    liberar: unsafe extern "C" fn(*mut c_void) -> c_int,
    atributos: unsafe extern "C" fn(*mut Display, Window, *mut XWindowAttributes) -> c_int,
    imagen: unsafe extern "C" fn(*mut Display, c_ulong, c_int, c_int, c_uint, c_uint, c_ulong, c_int) -> *mut XImage,
    manejador: unsafe extern "C" fn(ManejadorError) -> ManejadorError,
    sincronizar: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
    liberar_pixmap: unsafe extern "C" fn(*mut Display, c_ulong) -> c_int,
    arbol: unsafe extern "C" fn(*mut Display, Window, *mut Window, *mut Window, *mut *mut Window, *mut c_uint) -> c_int,
    redirigir: Option<unsafe extern "C" fn(*mut Display, Window, c_int)>,
    desredirigir: Option<unsafe extern "C" fn(*mut Display, Window, c_int)>,
    pixmap_de: Option<unsafe extern "C" fn(*mut Display, Window) -> c_ulong>,
}

unsafe impl Send for X11 {}
unsafe impl Sync for X11 {}

fn x11() -> Option<&'static X11> {
    static X: OnceLock<Option<X11>> = OnceLock::new();
    X.get_or_init(|| unsafe {
        let lib = Library::new("libX11.so.6").ok()?;
        let comp = Library::new("libXcomposite.so.1").ok();
        macro_rules! f {
            ($l:expr, $n:literal) => {
                *$l.get(concat!($n, "\0").as_bytes()).ok()?
            };
        }
        macro_rules! g {
            ($n:literal) => {
                comp.as_ref().and_then(|c| c.get(concat!($n, "\0").as_bytes()).ok().map(|s| *s))
            };
        }
        Some(X11 {
            abrir: f!(lib, "XOpenDisplay"),
            cerrar: f!(lib, "XCloseDisplay"),
            raiz: f!(lib, "XDefaultRootWindow"),
            atomo: f!(lib, "XInternAtom"),
            propiedad: f!(lib, "XGetWindowProperty"),
            liberar: f!(lib, "XFree"),
            atributos: f!(lib, "XGetWindowAttributes"),
            imagen: f!(lib, "XGetImage"),
            manejador: f!(lib, "XSetErrorHandler"),
            sincronizar: f!(lib, "XSync"),
            liberar_pixmap: f!(lib, "XFreePixmap"),
            arbol: f!(lib, "XQueryTree"),
            redirigir: g!("XCompositeRedirectWindow"),
            desredirigir: g!("XCompositeUnredirectWindow"),
            pixmap_de: g!("XCompositeNameWindowPixmap"),
            _comp: comp,
            _lib: lib,
        })
    })
    .as_ref()
}

static HUBO_ERROR: AtomicBool = AtomicBool::new(false);
/// Las llamadas de aquí, de una en una (el manejador de errores es de todo el proceso).
static UNA_A_LA_VEZ: Mutex<()> = Mutex::new(());

unsafe extern "C" fn anotar_error(_d: *mut Display, _e: *mut c_void) -> c_int {
    HUBO_ERROR.store(true, Ordering::SeqCst);
    0
}

/// Abre una conexión con el manejador que solo anota; al acabar [f], sincroniza, lo devuelve y cierra.
fn con_display<T>(f: impl FnOnce(&X11, *mut Display) -> Option<T>) -> Option<T> {
    let x = x11()?;
    let _cerrojo = UNA_A_LA_VEZ.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let d = (x.abrir)(std::ptr::null());
        if d.is_null() {
            return None;
        }
        HUBO_ERROR.store(false, Ordering::SeqCst);
        let antes = (x.manejador)(Some(anotar_error));
        let r = f(x, d);
        (x.sincronizar)(d, 0);
        (x.manejador)(antes);
        (x.cerrar)(d);
        r
    }
}

fn atomo(x: &X11, d: *mut Display, nombre: &str) -> Atom {
    let c = CString::new(nombre).unwrap_or_default();
    unsafe { (x.atomo)(d, c.as_ptr(), 0) }
}

/// Una propiedad de [w]: (formato, bytes). Formato 32 = elementos de `long`.
fn propiedad(x: &X11, d: *mut Display, w: Window, p: Atom, tipo: Atom) -> Option<(c_int, Vec<u8>, usize)> {
    unsafe {
        let mut real: Atom = 0;
        let mut formato: c_int = 0;
        let mut n: c_ulong = 0;
        let mut sobra: c_ulong = 0;
        let mut datos: *mut c_uchar = std::ptr::null_mut();
        // AnyPropertyType = 0
        let ok = (x.propiedad)(d, w, p, 0, 65_536, 0, tipo, &mut real, &mut formato, &mut n, &mut sobra, &mut datos);
        if ok != 0 || datos.is_null() || real == 0 {
            if !datos.is_null() {
                (x.liberar)(datos as *mut c_void);
            }
            return None;
        }
        let tam = match formato {
            8 => n as usize,
            16 => n as usize * std::mem::size_of::<i16>(),
            32 => n as usize * std::mem::size_of::<c_long>(),
            _ => 0,
        };
        let v = std::slice::from_raw_parts(datos, tam).to_vec();
        (x.liberar)(datos as *mut c_void);
        Some((formato, v, n as usize))
    }
}

fn largos(v: &[u8]) -> Vec<c_ulong> {
    v.chunks_exact(std::mem::size_of::<c_ulong>()).map(|c| c_ulong::from_ne_bytes(c.try_into().unwrap())).collect()
}

/// Una ventana que se puede compartir.
pub struct Ventana {
    pub id: i64,
    pub titulo: String,
    pub ancho: i32,
    pub alto: i32,
    pub minimizada: bool,
}

/// Las ventanas que se pueden compartir, según el gestor de ventanas.
/// Las hijas directas de [w] (XQueryTree).
fn hijas(x: &X11, d: *mut Display, w: Window) -> Vec<Window> {
    unsafe {
        let (mut r, mut p, mut h, mut n): (Window, Window, *mut Window, c_uint) = (0, 0, std::ptr::null_mut(), 0);
        if (x.arbol)(d, w, &mut r, &mut p, &mut h, &mut n) == 0 || h.is_null() {
            return Vec::new();
        }
        let v = std::slice::from_raw_parts(h, n as usize).to_vec();
        (x.liberar)(h as *mut c_void);
        v
    }
}

pub fn listar() -> Vec<Ventana> {
    con_display(|x, d| {
        let raiz = unsafe { (x.raiz)(d) };
        // La lista del gestor de ventanas (EWMH); si no la publica (WSLg, gestores sin EWMH), el árbol desde la raíz: las
        // ventanas de primer nivel con nombre y, si son marcos del gestor, la de dentro que lo tenga.
        let lista_wm = propiedad(x, d, raiz, atomo(x, d, "_NET_CLIENT_LIST"), 33 /* XA_WINDOW */).map(|(_, v, _)| largos(&v));
        let candidatas: Vec<Window> = match lista_wm {
            Some(l) if !l.is_empty() => l,
            _ => {
                let wm_name = 39 as Atom;
                let tiene_nombre = |w: Window| propiedad(x, d, w, wm_name, 31).is_some() || propiedad(x, d, w, atomo(x, d, "_NET_WM_NAME"), atomo(x, d, "UTF8_STRING")).is_some();
                hijas(x, d, raiz)
                    .into_iter()
                    .filter_map(|w| if tiene_nombre(w) { Some(w) } else { hijas(x, d, w).into_iter().find(|&c| tiene_nombre(c)) })
                    .collect()
            }
        };
        let datos: Vec<u8> = candidatas.iter().flat_map(|w| w.to_ne_bytes()).collect();
        let yo = std::process::id() as c_ulong;
        let (wm_pid, wm_nombre, utf8, tipo, normal, estado, oculta) = (
            atomo(x, d, "_NET_WM_PID"),
            atomo(x, d, "_NET_WM_NAME"),
            atomo(x, d, "UTF8_STRING"),
            atomo(x, d, "_NET_WM_WINDOW_TYPE"),
            atomo(x, d, "_NET_WM_WINDOW_TYPE_NORMAL"),
            atomo(x, d, "_NET_WM_STATE"),
            atomo(x, d, "_NET_WM_STATE_HIDDEN"),
        );
        let mut lista = Vec::new();
        for w in largos(&datos) {
            if let Some((_, p, _)) = propiedad(x, d, w, wm_pid, 6 /* XA_CARDINAL */) {
                if largos(&p).first() == Some(&yo) {
                    continue;
                }
            }
            if let Some((_, t, _)) = propiedad(x, d, w, tipo, 4 /* XA_ATOM */) {
                let tipos = largos(&t);
                if !tipos.is_empty() && !tipos.contains(&normal) {
                    continue;
                }
            }
            let titulo = propiedad(x, d, w, wm_nombre, utf8)
                .or_else(|| propiedad(x, d, w, 39 /* XA_WM_NAME */, 31 /* XA_STRING */))
                .map(|(_, b, _)| String::from_utf8_lossy(&b).trim_end_matches('\0').to_string())
                .unwrap_or_default();
            if titulo.trim().is_empty() {
                continue;
            }
            let minimizada = propiedad(x, d, w, estado, 4).map(|(_, s, _)| largos(&s).contains(&oculta)).unwrap_or(false);
            let mut a: XWindowAttributes = unsafe { std::mem::zeroed() };
            if unsafe { (x.atributos)(d, w, &mut a) } == 0 {
                continue;
            }
            lista.push(Ventana { id: w as i64, titulo, ancho: a.width, alto: a.height, minimizada });
        }
        Some(lista)
    })
    .unwrap_or_default()
}

/// La imagen de la ventana [id]: `(ancho, alto, BGRA de arriba abajo)`, o None si ya no existe o no se ve (minimizada).
pub fn capturar(id: i64) -> Option<(i32, i32, Vec<u8>)> {
    con_display(|x, d| unsafe {
        let w = id as Window;
        let mut a: XWindowAttributes = std::mem::zeroed();
        if (x.atributos)(d, w, &mut a) == 0 || HUBO_ERROR.load(Ordering::SeqCst) || a.map_state != 2 /* IsViewable */ {
            return None;
        }
        let (ancho, alto) = (a.width, a.height);
        if ancho <= 0 || alto <= 0 || ancho > 16_384 || alto > 16_384 {
            return None;
        }
        // Con XComposite, la imagen de la ventana aunque esté tapada; si no, lo que se ve de ella.
        let mut pixmap: c_ulong = 0;
        if let (Some(redirigir), Some(pixmap_de)) = (x.redirigir, x.pixmap_de) {
            redirigir(d, w, 0 /* CompositeRedirectAutomatic */);
            pixmap = pixmap_de(d, w);
        }
        let origen = if pixmap != 0 { pixmap } else { w };
        let img = (x.imagen)(d, origen, 0, 0, ancho as c_uint, alto as c_uint, !0, 2 /* ZPixmap */);
        (x.sincronizar)(d, 0);
        let mut salida = None;
        if !img.is_null() && !HUBO_ERROR.load(Ordering::SeqCst) {
            let im = &*img;
            if im.bits_per_pixel == 32 && !im.data.is_null() && im.byte_order == 0 /* LSBFirst */ {
                let mut px = vec![0u8; (ancho as usize) * (alto as usize) * 4];
                for y in 0..alto as usize {
                    let fila = std::slice::from_raw_parts((im.data as *const u8).add(y * im.bytes_per_line as usize), ancho as usize * 4);
                    px[y * ancho as usize * 4..(y + 1) * ancho as usize * 4].copy_from_slice(fila);
                }
                salida = Some((ancho, alto, px));
            }
        }
        if !img.is_null() {
            if let Some(destruir) = (*img).f.destroy_image {
                destruir(img);
            }
        }
        if pixmap != 0 {
            (x.liberar_pixmap)(d, pixmap);
            if let Some(desredirigir) = x.desredirigir {
                desredirigir(d, w, 0);
            }
        }
        salida
    })
}

#[cfg(test)]
mod pruebas {
    //! A petición (`PRIVCHAT_X11_PRUEBA=1` y `PRIVCHAT_JAVA` = un `java`): abre una ventana magenta en OTRO proceso (un
    //! `java` con una ventana), y comprueba que se lista con su título, que se pinta y que, cerrada, ya no.
    use super::*;

    #[test]
    fn listaYPintaUnaVentanaDeOtroProceso() {
        if std::env::var("PRIVCHAT_X11_PRUEBA").ok().as_deref() != Some("1") {
            return;
        }
        let java = std::env::var("PRIVCHAT_JAVA").expect("PRIVCHAT_JAVA");
        let dir = std::env::temp_dir().join(format!("privchat-x11-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fuente = dir.join("VentanaDePrueba.java");
        std::fs::write(&fuente, "import javax.swing.*; import java.awt.*; public class VentanaDePrueba { public static void main(String[] a) throws Exception { SwingUtilities.invokeAndWait(() -> { JFrame f = new JFrame(a[0]); JPanel p = new JPanel(); p.setBackground(new Color(255, 0, 255)); f.setContentPane(p); f.setBounds(100, 100, 520, 320); f.setVisible(true); }); Thread.sleep(60000); System.exit(0); } }").unwrap();
        let titulo = format!("PrivChat prueba x11 {}", std::process::id());
        let mut otro = std::process::Command::new(java).arg(&fuente).arg(&titulo).spawn().unwrap();
        let t0 = std::time::Instant::now();
        let mut v = None;
        while v.is_none() && t0.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            v = listar().into_iter().find(|w| w.titulo == titulo);
        }
        let v = v.expect("se lista la ventana del otro proceso");
        std::thread::sleep(std::time::Duration::from_millis(800));
        let (w, h, px) = capturar(v.id).expect("se pinta");
        let magenta = px.chunks_exact(4).filter(|p| p[2] > 200 && p[0] > 200 && p[1] < 60).count();
        let por_ciento = magenta * 100 / (w as usize * h as usize);
        println!("X11: {} ventanas · la de prueba {}x{} · {} % magenta · composite {}", listar().len(), w, h, por_ciento, x11().unwrap().pixmap_de.is_some());
        assert!(por_ciento > 60, "{por_ciento} % magenta");
        otro.kill().ok();
        otro.wait().ok();
        std::thread::sleep(std::time::Duration::from_millis(800));
        assert!(capturar(v.id).is_none(), "cerrada, ya no se pinta");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
