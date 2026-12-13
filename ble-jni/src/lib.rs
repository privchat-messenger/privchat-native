//! Bluetooth LE del PC para «En persona» y el Buzón del bot: la misma frontera
//! JNI (`BleNative` en `nucleo/src/jvmMain/.../transport/`) con dos motores.
//!
//! - **Linux** ([linux]): BlueZ por D-Bus con `bluer`; anuncia como Android
//!   (datos de fabricante 0xFFFF) y deja elegir el adaptador.
//! - **macOS** ([macos]): CoreBluetooth; anuncia como el iPhone (UUID de
//!   servicio), porque macOS tampoco deja poner datos de fabricante, y usa el
//!   Bluetooth que tenga el sistema (docs/diseno-bluetooth-pc.md §5).
//!
//! En los dos, el canal es L2CAP orientado a conexión sin cifrado de enlace y
//! los manejadores que ve Kotlin son identificadores, no punteros.

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "macos")]
mod macos;

/// Cómo está el Bluetooth, en bits, para la vigilancia de `MedioBleLinux`
/// (`nativeEstado`): 1 = el adaptador está y encendido (en macOS, los dos
/// gestores de CoreBluetooth en `PoweredOn`); 2 = escaneando; 4 = anunciando.
/// Sin el 1, los otros dos no cuentan: un adaptador que no está no escanea.
pub(crate) fn estado_bits(listo: bool, escaneando: bool, anunciando: bool) -> i32 {
    if !listo {
        return 0;
    }
    1 | if escaneando { 2 } else { 0 } | if anunciando { 4 } else { 0 }
}

#[cfg(test)]
mod pruebas_estado {
    use super::estado_bits;

    #[test]
    fn sin_adaptador_no_hay_nada_mas() {
        assert_eq!(estado_bits(false, true, true), 0);
    }

    #[test]
    fn cada_cosa_su_bit() {
        assert_eq!(estado_bits(true, false, false), 1);
        assert_eq!(estado_bits(true, true, false), 3);
        assert_eq!(estado_bits(true, false, true), 5);
        assert_eq!(estado_bits(true, true, true), 7);
    }
}
