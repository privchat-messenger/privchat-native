// «Compartir» de Windows hacia PrivChat (docs/diseno-diario-notas.md, J33): lo que otra app entrega cuando la persona
// elige PrivChat en la hoja de compartir del sistema. Solo existe con identidad de paquete (el .msix de la Store, que
// declara `windows.shareTarget`); en cualquier otra copia, Windows no lanza la app así y aquí no hay nada que leer.
//
// Windows arranca un proceso nuevo y le pasa la activación; `AppInstance::GetActivatedEventArgs` la devuelve una sola
// vez. Se leen el título, el texto, el enlace y las rutas de los ficheros; nada más. El contenido no se toca aquí: lo
// sella la app (`DepositoNotas.dejar`) y lo recoge la ventana que tenga el almacén abierto.

use std::sync::Mutex;
use windows::core::Interface;
use windows::ApplicationModel::Activation::{ActivationKind, ShareTargetActivatedEventArgs};
use windows::ApplicationModel::AppInstance;
use windows::ApplicationModel::DataTransfer::ShareTarget::ShareOperation;
use windows::ApplicationModel::DataTransfer::StandardDataFormats;

pub struct Compartido {
    pub titulo: String,
    pub texto: String,
    pub ficheros: Vec<String>,
    /// Elementos que no son ficheros con ruta (una imagen que solo existe en memoria en la otra app): no se pueden leer.
    pub sin_ruta: usize,
}

/// La operación en marcha: Windows espera que se le diga cuándo ha terminado.
// Por referencia ágil: la pregunta y el final pueden llegar por hilos distintos de la JVM.
static OPERACION: Mutex<Option<windows::core::AgileReference<ShareOperation>>> = Mutex::new(None);

/// Lo compartido, o `None` si este proceso no lo lanzó «Compartir». Solo contesta la primera vez.
pub fn recibir() -> Option<Compartido> {
    let args = AppInstance::GetActivatedEventArgs().ok()?;
    if args.Kind().ok()? != ActivationKind::ShareTarget {
        return None;
    }
    let st: ShareTargetActivatedEventArgs = args.cast().ok()?;
    let op = st.ShareOperation().ok()?;
    let datos = op.Data().ok()?;
    let _ = op.ReportStarted();

    let titulo = datos.Properties().and_then(|p| p.Title()).map(|t| t.to_string()).unwrap_or_default();
    let tiene = |f: windows::core::Result<windows::core::HSTRING>| f.and_then(|f| datos.Contains(&f)).unwrap_or(false);
    let mut partes: Vec<String> = Vec::new();
    if tiene(StandardDataFormats::WebLink()) {
        if let Ok(u) = datos.GetWebLinkAsync().and_then(|a| a.join()).and_then(|u| u.AbsoluteUri()) {
            partes.push(u.to_string());
        }
    }
    if tiene(StandardDataFormats::Text()) {
        if let Ok(t) = datos.GetTextAsync().and_then(|a| a.join()) {
            let t = t.to_string();
            if !t.trim().is_empty() && !partes.iter().any(|p| p == t.trim()) {
                partes.push(t);
            }
        }
    }
    let mut ficheros = Vec::new();
    let mut sin_ruta = 0;
    if tiene(StandardDataFormats::StorageItems()) {
        if let Ok(items) = datos.GetStorageItemsAsync().and_then(|a| a.join()) {
            for item in &items {
                match item.Path().map(|p| p.to_string()) {
                    Ok(ruta) if !ruta.is_empty() => ficheros.push(ruta),
                    _ => sin_ruta += 1,
                }
            }
        }
    } else if tiene(StandardDataFormats::Bitmap()) {
        sin_ruta += 1;
    }
    let _ = op.ReportDataRetrieved();
    if let (Ok(mut g), Ok(agil)) = (OPERACION.lock(), windows::core::AgileReference::new(&op)) {
        *g = Some(agil);
    }
    Some(Compartido { titulo, texto: partes.join("\n"), ficheros, sin_ruta })
}

/// Le dice a Windows que se acabó (guardado o cancelado): cierra la hoja y vuelve a la app de origen.
pub fn terminar() {
    if let Ok(mut g) = OPERACION.lock() {
        if let Some(op) = g.take().and_then(|a| a.resolve().ok()) {
            let _ = op.ReportCompleted();
        }
    }
}
