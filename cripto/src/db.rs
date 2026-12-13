//! El `Almacen` de iOS: SQLCipher 4 por `rusqlite` (`bundled-sqlcipher`, con
//! CommonCrypto en Apple), detras de una frontera de solo bytes.
//!
//! El formato del fichero es el MISMO que el de sqlcipher-android en la app
//! y el de SQLite3MultipleCiphers en el escritorio (`AlmacenJdbc`): SQLCipher 4
//! por defecto —pagina de 4096, PBKDF2-HMAC-SHA512 con 256 000 iteraciones,
//! HMAC-SHA512 por pagina—, `PRAGMA key` con la passphrase tal cual y
//! `secure_delete = ON`. Una clave mala se detecta igual que en la app: al
//! tocar el esquema salta `file is not a database` (SQLITE_NOTADB).
//!
//! La conexion vive aqui, en Rust, y hacia fuera solo sale un identificador
//! (la leccion de la frontera nativa de la 2.5.0: nunca un puntero). Los
//! argumentos entran y las filas salen en un formato binario minimo:
//!
//! ```text
//! argumentos:  u32 n · n × valor
//! resultado:   u32 ncol · ncol × (u32 len · nombre) · u32 nfilas · nfilas × ncol × valor
//! valor:       u8 tipo (0 NULL, 1 texto, 2 blob, 3 entero, 4 real) ·
//!              texto/blob: u32 len · bytes;  entero: i64 BE;  real: f64 BE
//! ```

use rusqlite::types::{Value, ValueRef};
use rusqlite::{params_from_iter, Connection, ErrorCode, OpenFlags};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub const ERR_CLAVE: i32 = -4;

pub struct Base {
    conn: Connection,
    /// El resultado de la ultima consulta, hasta que `pc_db_resultado` lo recoja.
    pub resultado: Vec<u8>,
    pub error: String,
}

static SIGUIENTE: AtomicU64 = AtomicU64::new(1);

fn registro() -> &'static Mutex<HashMap<u64, Arc<Mutex<Base>>>> {
    static R: OnceLock<Mutex<HashMap<u64, Arc<Mutex<Base>>>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn base(h: u64) -> Option<Arc<Mutex<Base>>> {
    registro().lock().ok()?.get(&h).cloned()
}

/// Abre o crea la base; Err(true) = la clave no es la que la cifro.
pub fn abrir(ruta: &str, clave: &str) -> Result<u64, (bool, String)> {
    let conn = Connection::open(ruta).map_err(|e| (false, e.to_string()))?;
    let preparar = || -> rusqlite::Result<()> {
        conn.pragma_update(None, "key", clave)?;
        conn.pragma_update(None, "secure_delete", "ON")?;
        // Tocar el esquema es lo que hace saltar NOTADB con una clave mala.
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
        Ok(())
    };
    if let Err(e) = preparar() {
        let clave_mala = matches!(e.sqlite_error_code(), Some(ErrorCode::NotADatabase));
        return Err((clave_mala, e.to_string()));
    }
    let h = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
    let base = Base { conn, resultado: Vec::new(), error: String::new() };
    registro().lock().map_err(|e| (false, e.to_string()))?.insert(h, Arc::new(Mutex::new(base)));
    Ok(h)
}

/// Abre un SQLite **en claro y de solo lectura**: el MBTiles que la persona
/// importa (docs/diseno-lugar-en-mapa.md §7.1). Sin `PRAGMA key` (con
/// SQLCipher, ninguna clave = sin cifrar), sin crear el fichero si no existe y
/// sin poder escribir en el: un MBTiles hostil se lee, no se toca. Los mismos
/// `pc_db_consultar` de siempre sirven para recorrerlo.
pub fn abrir_solo_lectura(ruta: &str) -> Result<u64, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(ruta, flags).map_err(|e| e.to_string())?;
    // Tocar el esquema: un fichero que no es SQLite (o uno cifrado) falla aqui.
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(())).map_err(|e| e.to_string())?;
    let h = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
    let base = Base { conn, resultado: Vec::new(), error: String::new() };
    registro().lock().map_err(|e| e.to_string())?.insert(h, Arc::new(Mutex::new(base)));
    Ok(h)
}

pub fn cerrar(h: u64) -> bool {
    registro().lock().ok().and_then(|mut r| r.remove(&h)).is_some()
}

fn leer_u32(b: &[u8], pos: &mut usize) -> Option<u32> {
    let v = u32::from_be_bytes(b.get(*pos..*pos + 4)?.try_into().ok()?);
    *pos += 4;
    Some(v)
}

fn leer_bytes<'a>(b: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let n = leer_u32(b, pos)? as usize;
    let s = b.get(*pos..*pos + n)?;
    *pos += n;
    Some(s)
}

/// Los argumentos del formato binario a valores de SQLite.
pub fn argumentos(b: &[u8]) -> Option<Vec<Value>> {
    if b.is_empty() {
        return Some(Vec::new());
    }
    let mut pos = 0;
    let n = leer_u32(b, &mut pos)?;
    let mut v = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let tipo = *b.get(pos)?;
        pos += 1;
        v.push(match tipo {
            0 => Value::Null,
            1 => Value::Text(String::from_utf8(leer_bytes(b, &mut pos)?.to_vec()).ok()?),
            2 => Value::Blob(leer_bytes(b, &mut pos)?.to_vec()),
            3 => {
                let x = i64::from_be_bytes(b.get(pos..pos + 8)?.try_into().ok()?);
                pos += 8;
                Value::Integer(x)
            }
            4 => {
                let x = f64::from_be_bytes(b.get(pos..pos + 8)?.try_into().ok()?);
                pos += 8;
                Value::Real(x)
            }
            _ => return None,
        });
    }
    Some(v)
}

fn poner_u32(out: &mut Vec<u8>, v: usize) {
    out.extend_from_slice(&(v as u32).to_be_bytes());
}

fn poner_valor(out: &mut Vec<u8>, v: ValueRef<'_>) {
    match v {
        ValueRef::Null => out.push(0),
        ValueRef::Text(t) => {
            out.push(1);
            poner_u32(out, t.len());
            out.extend_from_slice(t);
        }
        ValueRef::Blob(b) => {
            out.push(2);
            poner_u32(out, b.len());
            out.extend_from_slice(b);
        }
        ValueRef::Integer(i) => {
            out.push(3);
            out.extend_from_slice(&i.to_be_bytes());
        }
        ValueRef::Real(r) => {
            out.push(4);
            out.extend_from_slice(&r.to_be_bytes());
        }
    }
}

/// Una sentencia sin resultado. Se agotan las filas que pudiera devolver
/// (un PRAGMA con valor, por ejemplo), que es lo que hace `execSQL` en Android.
pub fn ejecutar(base: &mut Base, sql: &str, args: Vec<Value>) -> rusqlite::Result<()> {
    let mut st = base.conn.prepare(sql)?;
    let mut filas = st.query(params_from_iter(args))?;
    while filas.next()?.is_some() {}
    Ok(())
}

/// Una consulta: deja el resultado serializado en `base.resultado` y devuelve su longitud.
pub fn consultar(base: &mut Base, sql: &str, args: Vec<Value>) -> rusqlite::Result<usize> {
    let mut out = Vec::new();
    {
        let mut st = base.conn.prepare(sql)?;
        let nombres: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
        poner_u32(&mut out, nombres.len());
        for n in &nombres {
            poner_u32(&mut out, n.len());
            out.extend_from_slice(n.as_bytes());
        }
        let ncol = nombres.len();
        let pos_nfilas = out.len();
        poner_u32(&mut out, 0);
        let mut nfilas = 0usize;
        let mut filas = st.query(params_from_iter(args))?;
        while let Some(fila) = filas.next()? {
            for i in 0..ncol {
                poner_valor(&mut out, fila.get_ref(i)?);
            }
            nfilas += 1;
        }
        out[pos_nfilas..pos_nfilas + 4].copy_from_slice(&(nfilas as u32).to_be_bytes());
    }
    base.resultado = out;
    Ok(base.resultado.len())
}

/// Recifra con otra passphrase y compacta, como la app y `AlmacenJdbc`.
pub fn recifrar(base: &mut Base, nueva: &str) -> rusqlite::Result<()> {
    base.conn.pragma_update(None, "rekey", nueva)?;
    base.conn.execute_batch("VACUUM")
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn arg_texto(out: &mut Vec<u8>, s: &str) {
        out.push(1);
        poner_u32(out, s.len());
        out.extend_from_slice(s.as_bytes());
    }

    #[test]
    fn abre_ejecuta_consulta_y_rechaza_la_clave_mala() {
        let dir = std::env::temp_dir().join(format!("privchat-db-{}", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        let ruta = dir.to_str().unwrap();
        let h = abrir(ruta, "clave buena").expect("abre");
        {
            let b = base(h).unwrap();
            let mut b = b.lock().unwrap();
            ejecutar(&mut b, "CREATE TABLE t (id INTEGER PRIMARY KEY, nombre TEXT, datos BLOB, x REAL)", vec![]).unwrap();
            let mut args = Vec::new();
            poner_u32(&mut args, 3);
            arg_texto(&mut args, "ana");
            args.push(2);
            poner_u32(&mut args, 2);
            args.extend_from_slice(&[9, 8]);
            args.push(4);
            args.extend_from_slice(&1.5f64.to_be_bytes());
            ejecutar(&mut b, "INSERT INTO t (nombre, datos, x) VALUES (?, ?, ?)", argumentos(&args).unwrap()).unwrap();
            let n = consultar(&mut b, "SELECT id, nombre, datos, x, NULL FROM t", vec![]).unwrap();
            assert!(n > 0);
            let r = &b.resultado;
            let mut pos = 0;
            assert_eq!(leer_u32(r, &mut pos), Some(5));
            for esperado in ["id", "nombre", "datos", "x", "NULL"] {
                assert_eq!(leer_bytes(r, &mut pos).unwrap(), esperado.as_bytes());
            }
            assert_eq!(leer_u32(r, &mut pos), Some(1));
            assert_eq!(r[pos], 3); // id entero
            pos += 9;
            assert_eq!(r[pos], 1); // nombre texto
            pos += 1;
            assert_eq!(leer_bytes(r, &mut pos).unwrap(), b"ana");
            assert_eq!(r[pos], 2);
            pos += 1;
            assert_eq!(leer_bytes(r, &mut pos).unwrap(), &[9, 8]);
            assert_eq!(r[pos], 4);
            pos += 9;
            assert_eq!(r[pos], 0);
            recifrar(&mut b, "clave nueva").unwrap();
        }
        assert!(cerrar(h));
        let e = abrir(ruta, "clave buena").err().expect("la vieja ya no abre");
        assert!(e.0, "{}", e.1);
        assert!(e.1.contains("file is not a database"), "{}", e.1);
        let h2 = abrir(ruta, "clave nueva").expect("la nueva abre");
        assert!(cerrar(h2));
        let _ = std::fs::remove_file(&dir);
    }

    /// El MBTiles importado (docs/diseno-lugar-en-mapa.md §7.1): un SQLite en
    /// claro se lee; no se puede escribir en el; una base cifrada, un fichero
    /// que no es SQLite o uno que no existe no abren (y no se crea nada).
    #[test]
    fn abre_un_sqlite_en_claro_solo_para_leer() {
        let ruta_p = std::env::temp_dir().join(format!("privchat-mbtiles-{}.mbtiles", std::process::id()));
        let _ = std::fs::remove_file(&ruta_p);
        {
            let c = Connection::open(&ruta_p).unwrap();
            c.execute_batch("CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB); INSERT INTO tiles VALUES (1, 0, 1, x'89504E47');").unwrap();
        }
        let ruta = ruta_p.to_str().unwrap();
        let h = abrir_solo_lectura(ruta).expect("abre en claro");
        {
            let b = base(h).unwrap();
            let mut b = b.lock().unwrap();
            assert!(consultar(&mut b, "SELECT zoom_level, tile_data FROM tiles", vec![]).unwrap() > 0);
            assert!(ejecutar(&mut b, "DELETE FROM tiles", vec![]).is_err(), "solo lectura");
        }
        assert!(cerrar(h));

        let no_existe = std::env::temp_dir().join(format!("privchat-no-existe-{}.mbtiles", std::process::id()));
        assert!(abrir_solo_lectura(no_existe.to_str().unwrap()).is_err());
        assert!(!no_existe.exists(), "no se crea nada");

        let basura = std::env::temp_dir().join(format!("privchat-basura-{}.mbtiles", std::process::id()));
        std::fs::write(&basura, vec![0x55u8; 8192]).unwrap();
        assert!(abrir_solo_lectura(basura.to_str().unwrap()).is_err());

        let cifrada = std::env::temp_dir().join(format!("privchat-cifrada-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&cifrada);
        let hc = abrir(cifrada.to_str().unwrap(), "clave").unwrap();
        {
            let b = base(hc).unwrap();
            let mut b = b.lock().unwrap();
            ejecutar(&mut b, "CREATE TABLE tiles (x INTEGER)", vec![]).unwrap();
        }
        assert!(cerrar(hc));
        assert!(abrir_solo_lectura(cifrada.to_str().unwrap()).is_err(), "una base cifrada no abre en claro");
        for f in [ruta_p, basura, cifrada] {
            let _ = std::fs::remove_file(f);
        }
    }
}
