//! IntegraciÃ³n con Twitch: inicio de sesiÃ³n, clave de emisiÃ³n, informaciÃ³n del
//! canal (Helix) y chat (IRC).
#[cfg(target_os = "macos")]

pub mod api;
pub mod chat;
pub mod commands;
pub mod http;

/// Client ID de la aplicaciÃ³n registrada en <https://dev.twitch.tv/console/apps>
/// (tipo de cliente Â«PÃºblicoÂ», categorÃ­a Â«Broadcasting SuiteÂ»). No es secreto,
/// pero no va en el cÃ³digo: asÃ­ una copia compilada por otros no se presenta en
/// Twitch como esta app. Se fija al compilar (`MIDULIVE_TWITCH_CLIENT_ID` en el
/// entorno o en `.env.local`, ver `build.rs`) o al ejecutar con esa variable.
pub fn client_id() -> Option<String> {
    // Los tests nunca hablan con Twitch.
    if cfg!(test) {
        return None;
    }
    std::env::var("MIDULIVE_TWITCH_CLIENT_ID")
        .ok()
        .or_else(|| option_env!("MIDULIVE_TWITCH_CLIENT_ID").map(str::to_string))
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}
