// Las ventanas del sistema para «Compartir pantalla → Ventanas» (docs/diseno-vista-llamada.md §3.4, F-D), en Windows.
//
// Las funciones del sistema se declaran a mano (`extern "system"`), como `h264_vt.rs` hace con los marcos de Apple:
// sin tocar `Cargo.toml` (decisión del 30-11). Solo se leen títulos, tamaños y la imagen de la ventana elegida; nada se
// escribe, nada se mueve, ninguna ventana se toca.
//
// - Lista: las ventanas de primer nivel visibles, con título, sin las de herramientas, sin las ocultas por el
//   escritorio virtual (DWM «cloaked»), sin las que tienen dueño (diálogos) y sin las de este mismo proceso (PrivChat).
// - Imagen: `PrintWindow` con `PW_RENDERFULLCONTENT`, que la pinta aunque esté tapada por otras (alguna app de vídeo o
//   de juegos sale negra). Minimizada no hay imagen: se dice y la emisión se pausa.

use std::ffi::c_void;

type Hwnd = isize;
type Bool = i32;
type Lparam = isize;
type Hdc = isize;
type Hgdiobj = isize;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colores: [u32; 1],
}

#[link(name = "user32")]
extern "system" {
    fn EnumWindows(cb: extern "system" fn(Hwnd, Lparam) -> Bool, l: Lparam) -> Bool;
    fn IsWindow(h: Hwnd) -> Bool;
    fn IsWindowVisible(h: Hwnd) -> Bool;
    fn IsIconic(h: Hwnd) -> Bool;
    fn GetWindowTextLengthW(h: Hwnd) -> i32;
    fn GetWindowTextW(h: Hwnd, s: *mut u16, n: i32) -> i32;
    fn GetWindowRect(h: Hwnd, r: *mut Rect) -> Bool;
    fn GetWindowThreadProcessId(h: Hwnd, pid: *mut u32) -> u32;
    fn GetWindowLongPtrW(h: Hwnd, indice: i32) -> isize;
    fn GetWindow(h: Hwnd, cmd: u32) -> Hwnd;
    fn PrintWindow(h: Hwnd, dc: Hdc, flags: u32) -> Bool;
    fn GetDC(h: Hwnd) -> Hdc;
    fn ReleaseDC(h: Hwnd, dc: Hdc) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(dc: Hdc) -> Hdc;
    fn CreateCompatibleBitmap(dc: Hdc, w: i32, h: i32) -> Hgdiobj;
    fn SelectObject(dc: Hdc, o: Hgdiobj) -> Hgdiobj;
    fn GetDIBits(dc: Hdc, bm: Hgdiobj, inicio: u32, lineas: u32, bits: *mut c_void, bi: *mut BitmapInfo, uso: u32) -> i32;
    fn DeleteObject(o: Hgdiobj) -> Bool;
    fn DeleteDC(dc: Hdc) -> Bool;
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmGetWindowAttribute(h: Hwnd, atributo: u32, p: *mut c_void, tam: u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcessId() -> u32;
}

const GWL_EXSTYLE: i32 = -20;
const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
const GW_OWNER: u32 = 4;
const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
const DWMWA_CLOAKED: u32 = 14;
const PW_RENDERFULLCONTENT: u32 = 2;

/// Una ventana que se puede compartir.
pub struct Ventana {
    pub id: i64,
    pub titulo: String,
    pub ancho: i32,
    pub alto: i32,
    pub minimizada: bool,
}

fn titulo(h: Hwnd) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        if n <= 0 {
            return String::new();
        }
        let mut b = vec![0u16; n as usize + 1];
        let l = GetWindowTextW(h, b.as_mut_ptr(), b.len() as i32);
        String::from_utf16_lossy(&b[..l.max(0) as usize])
    }
}

fn marco(h: Hwnd) -> Rect {
    let mut r = Rect::default();
    unsafe {
        let ok = DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut Rect as *mut c_void, std::mem::size_of::<Rect>() as u32);
        if ok != 0 {
            GetWindowRect(h, &mut r);
        }
    }
    r
}

extern "system" fn una(h: Hwnd, l: Lparam) -> Bool {
    let lista = unsafe { &mut *(l as *mut Vec<Ventana>) };
    unsafe {
        if IsWindowVisible(h) == 0 || GetWindow(h, GW_OWNER) != 0 {
            return 1;
        }
        if GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_TOOLWINDOW != 0 {
            return 1;
        }
        let mut oculta: u32 = 0;
        if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut oculta as *mut u32 as *mut c_void, 4) == 0 && oculta != 0 {
            return 1;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        if pid == GetCurrentProcessId() {
            return 1;
        }
    }
    let t = titulo(h);
    if t.trim().is_empty() {
        return 1;
    }
    let r = marco(h);
    let minimizada = unsafe { IsIconic(h) != 0 };
    lista.push(Ventana { id: h as i64, titulo: t, ancho: r.right - r.left, alto: r.bottom - r.top, minimizada });
    1
}

/// Las ventanas que se pueden compartir, en el orden del sistema (de delante a atrás).
pub fn listar() -> Vec<Ventana> {
    let mut lista: Vec<Ventana> = Vec::new();
    unsafe {
        EnumWindows(una, &mut lista as *mut Vec<Ventana> as Lparam);
    }
    lista
}

/// La imagen de la ventana [id]: `(ancho, alto, BGRA de arriba abajo)`, o None si ya no existe o está minimizada.
pub fn capturar(id: i64) -> Option<(i32, i32, Vec<u8>)> {
    let h = id as Hwnd;
    unsafe {
        if IsWindow(h) == 0 || IsIconic(h) != 0 {
            return None;
        }
        let mut r = Rect::default();
        if GetWindowRect(h, &mut r) == 0 {
            return None;
        }
        let (w, alto) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || alto <= 0 || w > 16_384 || alto > 16_384 {
            return None;
        }
        let pantalla = GetDC(0);
        if pantalla == 0 {
            return None;
        }
        let dc = CreateCompatibleDC(pantalla);
        let bm = CreateCompatibleBitmap(pantalla, w, alto);
        let mut salida = None;
        if dc != 0 && bm != 0 {
            let viejo = SelectObject(dc, bm);
            if PrintWindow(h, dc, PW_RENDERFULLCONTENT) != 0 {
                let mut bi = BitmapInfo {
                    header: BitmapInfoHeader {
                        bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                        bi_width: w,
                        bi_height: -alto,
                        bi_planes: 1,
                        bi_bit_count: 32,
                        bi_compression: 0,
                        bi_size_image: 0,
                        bi_x_pels_per_meter: 0,
                        bi_y_pels_per_meter: 0,
                        bi_clr_used: 0,
                        bi_clr_important: 0,
                    },
                    colores: [0],
                };
                let mut px = vec![0u8; (w as usize) * (alto as usize) * 4];
                SelectObject(dc, viejo);
                if GetDIBits(dc, bm, 0, alto as u32, px.as_mut_ptr() as *mut c_void, &mut bi, 0) == alto {
                    salida = Some((w, alto, px));
                }
            } else {
                SelectObject(dc, viejo);
            }
        }
        if bm != 0 {
            DeleteObject(bm);
        }
        if dc != 0 {
            DeleteDC(dc);
        }
        ReleaseDC(0, pantalla);
        salida
    }
}
