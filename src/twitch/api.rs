//! OAuth (flujo de cÃ³digo de dispositivo para clientes pÃºblicos) y la parte de
//! la API Helix que usa Midulive. Todas las funciones son bloqueantes.
#[cfg(target_os = "macos")]

use super::http::{self, Body, Response, form};
use anyhow::{Result, anyhow, bail};
use super::commands::Command;
use crate::i18n::tr;
use crate::oauth::TokenStore;
use std::collections::HashMap;
use serde::{Deserialize, Serialize};

const AUTH: &str = "https://id.twitch.tv/oauth2";
const HELIX: &str = "https://api.twitch.tv/helix";

/// Permisos: clave de emisiÃ³n, tÃ­tulo/categorÃ­a/etiquetas, chat y los comandos
/// de moderaciÃ³n del chat (Twitch los quitÃ³ del IRC y ahora van por la API).
pub const SCOPES: &str = "channel:read:stream_key channel:manage:broadcast chat:read chat:edit \
    moderator:manage:banned_users moderator:manage:chat_messages moderator:manage:chat_settings \
    moderator:manage:announcements moderator:manage:shoutouts channel:manage:raids \
    channel:manage:moderators channel:manage:vips channel:edit:commercial";

/// Permisos de `SCOPES` que no concede el token.
pub fn missing_scopes(granted: &[String]) -> Vec<&'static str> {
    SCOPES.split_whitespace().filter(|s| !granted.iter().any(|g| g == s)).collect()
}

/// Un 401 por falta de permisos no es un token caducado: renovar no lo arregla.
fn missing_scope(resp: &Response) -> bool {
    resp.status == 401 && resp.error_message().to_lowercase().contains("scope")
}

/// La sesiÃ³n ya no es vÃ¡lida (revocada o refresh token caducado): hay que volver a conectar.
#[derive(Debug)]
pub struct NeedsLogin;

impl std::fmt::Display for NeedsLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(
            "La sesiÃ³n de Twitch ha caducado: vuelve a conectar tu cuenta",
            "Your Twitch session has expired: reconnect your account",
        ))
    }
}

impl std::error::Error for NeedsLogin {}

pub fn needs_login(error: &anyhow::Error) -> bool {
    error.downcast_ref::<NeedsLogin>().is_some()
}

// ---------- Flujo de cÃ³digo de dispositivo ----------

#[derive(Clone, Debug, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    /// Incluye el cÃ³digo como parÃ¡metro: el usuario sÃ³lo tiene que aceptar.
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
}

pub enum DevicePoll {
    Pending,
    Done(Tokens),
}

pub fn start_device_flow(client_id: &str) -> Result<DeviceCode> {
    let body = form(&[("client_id", client_id), ("scopes", SCOPES)]);
    let resp = http::request("POST", &format!("{AUTH}/device"), &[], Body::Form(body))?;
    if !resp.ok() {
        bail!("{}", trf!("Twitch rechazÃ³ la solicitud ({}): {}", "Twitch rejected the request ({}): {}", resp.status, resp.error_message()));
    }
    resp.json()
}

pub fn poll_device(client_id: &str, device_code: &str) -> Result<DevicePoll> {
    let body = form(&[
        ("client_id", client_id),
        ("scopes", SCOPES),
        ("device_code", device_code),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ]);
    let resp = http::request("POST", &format!("{AUTH}/token"), &[], Body::Form(body))?;
    if resp.ok() {
        return Ok(DevicePoll::Done(resp.json()?));
    }
    match resp.error_message().as_str() {
        "authorization_pending" | "slow_down" => Ok(DevicePoll::Pending),
        "invalid device code" | "expired_token" => {
            bail!("{}", tr("El cÃ³digo ha caducado. Vuelve a intentarlo.", "The code has expired. Try again."))
        }
        "access_denied" => bail!("{}", tr("Has rechazado el acceso en Twitch.", "You denied access on Twitch.")),
        other => bail!("{}", trf!("Twitch rechazÃ³ el inicio de sesiÃ³n ({}): {other}", "Twitch rejected the sign-in ({}): {other}", resp.status)),
    }
}

fn refresh_tokens(client_id: &str, refresh_token: &str) -> Result<Tokens> {
    let body =
        form(&[("client_id", client_id), ("grant_type", "refresh_token"), ("refresh_token", refresh_token)]);
    let resp = http::request("POST", &format!("{AUTH}/token"), &[], Body::Form(body))?;
    match resp.status {
        200..=299 => resp.json(),
        400 | 401 => Err(NeedsLogin.into()),
        status => bail!(
            "{}",
            trf!(
                "No se pudo renovar la sesiÃ³n de Twitch ({status}): {}",
                "Could not renew the Twitch session ({status}): {}",
                resp.error_message()
            )
        ),
    }
}

/// Revoca el token (al desconectar). Los errores se ignoran: la sesiÃ³n se borra igual.
pub fn revoke(client_id: &str, token: &str) {
    let body = form(&[("client_id", client_id), ("token", token)]);
    if let Err(e) = http::request("POST", &format!("{AUTH}/revoke"), &[], Body::Form(body)) {
        log::warn!("No se pudo revocar el token de Twitch: {e:#}");
    }
}

// ---------- Cliente con renovaciÃ³n automÃ¡tica ----------

#[derive(Clone, Debug, Deserialize)]
pub struct User {
    pub id: String,
    pub login: String,
    pub display_name: String,
}

impl User {
    /// Editor de tÃ­tulo y notificaciÃ³n del directo (ventana emergente del panel de Twitch).
    pub fn edit_stream_info_url(&self) -> String {
        format!("https://dashboard.twitch.tv/popout/u/{}/stream-manager/edit-stream-info", self.login)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct ChannelInfo {
    pub title: String,
    pub game_id: String,
    pub game_name: String,
    pub broadcaster_language: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Category {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize)]
struct Data<T> {
    data: Vec<T>,
}

/// Cliente compartido entre hilos (API y chat). Renueva el token al recibir un 401.
pub struct Client {
    pub client_id: String,
    oauth: TokenStore,
}

impl Client {
    pub fn new(client_id: String, access: String, refresh: String) -> Self {
        Self { client_id, oauth: TokenStore::new(access, refresh) }
    }

    pub fn set_on_refresh(&self, callback: impl Fn(String, String) + Send + Sync + 'static) {
        self.oauth.set_on_refresh(callback);
    }

    pub fn tokens(&self) -> (String, String) {
        self.oauth.tokens()
    }

    pub fn access_token(&self) -> (String, u64) {
        self.oauth.access_token()
    }

    /// Renueva el token si nadie lo ha hecho desde `generation`. Twitch
    /// siempre devuelve un refresh token nuevo.
    pub fn refresh(&self, generation: u64) -> Result<()> {
        self.oauth.refresh(generation, |refresh| {
            let tokens = refresh_tokens(&self.client_id, refresh)?;
            Ok((tokens.access_token, Some(tokens.refresh_token)))
        })
    }

    /// Ejecuta la peticiÃ³n con el token actual; si caducÃ³, lo renueva y reintenta una vez.
    fn authed(&self, send: impl Fn(&str) -> Result<Response>) -> Result<Response> {
        let (token, generation) = self.access_token();
        let resp = send(&token)?;
        if resp.status != 401 || missing_scope(&resp) {
            return Ok(resp);
        }
        self.refresh(generation)?;
        let resp = send(&self.access_token().0)?;
        if resp.status == 401 && !missing_scope(&resp) {
            return Err(NeedsLogin.into());
        }
        Ok(resp)
    }

    /// Twitch pide validar el token al arrancar y cada hora. Devuelve los permisos concedidos.
    pub fn validate(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Validation {
            #[serde(default)]
            scopes: Vec<String>,
        }
        let resp = self.authed(|token| {
            let auth = format!("OAuth {token}");
            http::request("GET", &format!("{AUTH}/validate"), &[("Authorization", &auth)], Body::None)
        })?;
        if !resp.ok() {
            bail!("{}", trf!("Twitch no validÃ³ la sesiÃ³n ({}): {}", "Twitch did not validate the session ({}): {}", resp.status, resp.error_message()));
        }
        Ok(resp.json::<Validation>()?.scopes)
    }

    fn helix(&self, method: &str, path: &str, body: Option<&serde_json::Value>) -> Result<Response> {
        let url = format!("{HELIX}{path}");
        let resp = self.authed(|token| {
            let auth = format!("Bearer {token}");
            let headers = [("Authorization", auth.as_str()), ("Client-Id", self.client_id.as_str())];
            http::request(method, &url, &headers, body.map_or(Body::None, Body::Json))
        })?;
        if missing_scope(&resp) {
            bail!(
                "{}",
                trf!(
                    "Falta un permiso de Twitch ({}). Desconecta y vuelve a conectar tu cuenta en Ajustes â†’ EmisiÃ³n.",
                    "A Twitch permission is missing ({}). Disconnect and reconnect your account in Settings â†’ Stream.",
                    resp.error_message()
                )
            );
        }
        if !resp.ok() {
            bail!("{} ({})", resp.error_message(), resp.status);
        }
        Ok(resp)
    }

    fn first<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let data: Data<T> = self.helix("GET", path, None)?.json()?;
        data.data.into_iter().next().ok_or_else(|| anyhow!(tr("Twitch devolviÃ³ una respuesta vacÃ­a", "Twitch returned an empty response")))
    }

    pub fn user(&self) -> Result<User> {
        self.first("/users")
    }

    pub fn stream_key(&self, broadcaster_id: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Key {
            stream_key: String,
        }
        let key: Key = self.first(&format!("/streams/key?broadcaster_id={}", http::encode(broadcaster_id)))?;
        Ok(key.stream_key)
    }

    /// Espectadores del directo en curso (`None` si el canal no estÃ¡ en directo).
    pub fn viewers(&self, user_id: &str) -> Result<Option<u64>> {
        #[derive(Deserialize)]
        struct Stream {
            viewer_count: u64,
        }
        let data: Data<Stream> = self.helix("GET", &format!("/streams?user_id={}", http::encode(user_id)), None)?.json()?;
        Ok(data.data.first().map(|s| s.viewer_count))
    }

    pub fn channel(&self, broadcaster_id: &str) -> Result<ChannelInfo> {
        self.first(&format!("/channels?broadcaster_id={}", http::encode(broadcaster_id)))
    }

    pub fn update_channel(&self, broadcaster_id: &str, info: &ChannelInfo) -> Result<()> {
        let body = serde_json::json!({
            "title": info.title,
            // "0" o vacÃ­o quita la categorÃ­a.
            "game_id": if info.game_id.is_empty() { "0" } else { info.game_id.as_str() },
            "broadcaster_language": info.broadcaster_language,
            "tags": info.tags,
        });
        self.helix("PATCH", &format!("/channels?broadcaster_id={}", http::encode(broadcaster_id)), Some(&body))?;
        Ok(())
    }

    pub fn user_by_login(&self, login: &str) -> Result<User> {
        let data: Data<User> = self.helix("GET", &format!("/users?login={}", http::encode(login)), None)?.json()?;
        data.data.into_iter().next().ok_or_else(|| anyhow!(trf!("No existe el usuario Â«{login}Â»", "The user â€œ{login}â€ does not exist")))
    }

    /// URL de la foto de perfil de un usuario.
    pub fn avatar(&self, login: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Profile {
            profile_image_url: String,
        }
        let profile: Profile = self.first(&format!("/users?login={}", http::encode(login)))?;
        Ok(profile.profile_image_url)
    }

    /// Emotes globales y del canal: nombre â†’ id.
    pub fn emotes(&self, broadcaster_id: &str) -> Result<HashMap<String, String>> {
        #[derive(Deserialize)]
        struct Emote {
            id: String,
            name: String,
        }
        let mut emotes = HashMap::new();
        for path in ["/chat/emotes/global".to_string(), format!("/chat/emotes?broadcaster_id={}", http::encode(broadcaster_id))] {
            let data: Data<Emote> = self.helix("GET", &path, None)?.json()?;
            emotes.extend(data.data.into_iter().map(|e| (e.name, e.id)));
        }
        Ok(emotes)
    }

    /// Insignias del chat: las globales y las del canal (que las sustituyen,
    /// p. ej. las de suscriptor). Clave: (set_id, versiÃ³n) â†’ (tÃ­tulo, URL a 2x).
    pub fn badges(&self, broadcaster_id: &str) -> Result<HashMap<(String, String), (String, String)>> {
        #[derive(Deserialize)]
        struct Set {
            set_id: String,
            versions: Vec<Version>,
        }
        #[derive(Deserialize)]
        struct Version {
            id: String,
            title: String,
            image_url_2x: String,
        }
        let mut badges = HashMap::new();
        for path in ["/chat/badges/global".to_string(), format!("/chat/badges?broadcaster_id={}", http::encode(broadcaster_id))] {
            let data: Data<Set> = self.helix("GET", &path, None)?.json()?;
            for set in data.data {
                for v in set.versions {
                    badges.insert((set.set_id.clone(), v.id), (v.title, v.image_url_2x));
                }
            }
        }
        Ok(badges)
    }

    /// Ejecuta un comando del chat como el emisor `me` (su id). Devuelve el aviso para el chat.
    pub fn run_command(&self, me: &str, command: &Command) -> Result<String> {
        use serde_json::json;
        let b = http::encode(me);
        let ids = format!("broadcaster_id={b}&moderator_id={b}");
        let settings = |body: serde_json::Value, done: &str| -> Result<String> {
            self.helix("PATCH", &format!("/chat/settings?{ids}"), Some(&body))?;
            Ok(done.to_string())
        };
        let switch = |on: bool, enabled: &str, disabled: &str| if on { enabled.to_string() } else { disabled.to_string() };
        match command {
            Command::Me(_) => bail!("{}", tr("/me se envÃ­a por el chat", "/me is sent through the chat")),
            Command::Announce(message) => {
                self.helix("POST", &format!("/chat/announcements?{ids}"), Some(&json!({ "message": message })))?;
                Ok(tr("Anuncio enviado", "Announcement sent").into())
            }
            Command::Ban { user, reason } | Command::Timeout { user, reason, .. } => {
                let target = self.user_by_login(user)?;
                let mut data = json!({ "user_id": target.id });
                if !reason.is_empty() {
                    data["reason"] = json!(reason);
                }
                let done = match command {
                    Command::Timeout { seconds, .. } => {
                        data["duration"] = json!(seconds);
                        trf!("{} expulsado durante {seconds} s", "{} timed out for {seconds} s", target.display_name)
                    }
                    _ => trf!("{} ha sido baneado", "{} has been banned", target.display_name),
                };
                self.helix("POST", &format!("/moderation/bans?{ids}"), Some(&json!({ "data": data })))?;
                Ok(done)
            }
            Command::Unban(user) => {
                let target = self.user_by_login(user)?;
                self.helix("DELETE", &format!("/moderation/bans?{ids}&user_id={}", http::encode(&target.id)), None)?;
                Ok(trf!("{} ya puede volver a escribir", "{} can chat again", target.display_name))
            }
            Command::Clear => {
                self.helix("DELETE", &format!("/moderation/chat?{ids}"), None)?;
                Ok(tr("Chat vaciado", "Chat cleared").into())
            }
            Command::Slow(Some(secs)) => {
                settings(json!({ "slow_mode": true, "slow_mode_wait_time": secs }), &trf!("Modo lento: {secs} s", "Slow mode: {secs} s"))
            }
            Command::Slow(None) => settings(json!({ "slow_mode": false }), tr("Modo lento desactivado", "Slow mode off")),
            Command::Followers(Some(min)) => settings(
                json!({ "follower_mode": true, "follower_mode_duration": min }),
                &if *min == 0 {
                    tr("SÃ³lo seguidores", "Followers only").to_string()
                } else {
                    trf!("SÃ³lo seguidores desde hace {min} min", "Followers only (following for {min}+ min)")
                },
            ),
            Command::Followers(None) => settings(json!({ "follower_mode": false }), tr("Modo sÃ³lo seguidores desactivado", "Followers-only mode off")),
            Command::Subscribers(on) => settings(
                json!({ "subscriber_mode": on }),
                &switch(
                    *on,
                    tr("SÃ³lo suscriptores", "Subscribers only"),
                    tr("Modo sÃ³lo suscriptores desactivado", "Subscribers-only mode off"),
                ),
            ),
            Command::EmoteOnly(on) => {
                settings(
                    json!({ "emote_mode": on }),
                    &switch(*on, tr("SÃ³lo emotes", "Emotes only"), tr("Modo sÃ³lo emotes desactivado", "Emote-only mode off")),
                )
            }
            Command::UniqueChat(on) => settings(
                json!({ "unique_chat_mode": on }),
                &switch(
                    *on,
                    tr("Mensajes repetidos bloqueados", "Repeated messages blocked"),
                    tr("Mensajes repetidos permitidos", "Repeated messages allowed"),
                ),
            ),
            Command::Shoutout(user) => {
                let target = self.user_by_login(user)?;
                let to = http::encode(&target.id);
                self.helix("POST", &format!("/chat/shoutouts?from_broadcaster_id={b}&to_broadcaster_id={to}&moderator_id={b}"), None)?;
                Ok(trf!("Shoutout a {}", "Shoutout to {}", target.display_name))
            }
            Command::Raid(user) => {
                let target = self.user_by_login(user)?;
                let to = http::encode(&target.id);
                self.helix("POST", &format!("/raids?from_broadcaster_id={b}&to_broadcaster_id={to}"), None)?;
                Ok(trf!("Raid a {} en preparaciÃ³n", "Preparing a raid to {}", target.display_name))
            }
            Command::Unraid => {
                self.helix("DELETE", &format!("/raids?broadcaster_id={b}"), None)?;
                Ok(tr("Raid cancelada", "Raid canceled").into())
            }
            Command::Mod(user, on) | Command::Vip(user, on) => {
                let target = self.user_by_login(user)?;
                let path = if matches!(command, Command::Mod(..)) { "/moderation/moderators" } else { "/channels/vips" };
                let method = if *on { "POST" } else { "DELETE" };
                self.helix(method, &format!("{path}?broadcaster_id={b}&user_id={}", http::encode(&target.id)), None)?;
                let name = &target.display_name;
                Ok(match (matches!(command, Command::Mod(..)), *on) {
                    (true, true) => trf!("{name} ahora es moderador", "{name} is now a moderator"),
                    (true, false) => trf!("{name} ya no es moderador", "{name} is no longer a moderator"),
                    (false, true) => trf!("{name} ahora es VIP", "{name} is now a VIP"),
                    (false, false) => trf!("{name} ya no es VIP", "{name} is no longer a VIP"),
                })
            }
            Command::Marker(description) => {
                let mut body = json!({ "user_id": me });
                if !description.is_empty() {
                    body["description"] = json!(description);
                }
                self.helix("POST", "/streams/markers", Some(&body))?;
                Ok(tr("Marcador creado", "Marker created").into())
            }
            Command::Commercial(length) => {
                self.helix("POST", "/channels/commercial", Some(&json!({ "broadcaster_id": me, "length": length })))?;
                Ok(trf!("Pausa publicitaria de {length} s", "{length} s commercial break"))
            }
        }
    }

    pub fn search_categories(&self, query: &str) -> Result<Vec<Category>> {
        let data: Data<Category> =
            self.helix("GET", &format!("/search/categories?first=8&query={}", http::encode(query)), None)?.json()?;
        Ok(data.data)
    }
}

/// Etiquetas de Twitch: hasta 10, de 1 a 25 caracteres, sÃ³lo letras y nÃºmeros.
/// Se separan por comas o espacios; se ignoran duplicados y `#`.
pub fn parse_tags(text: &str) -> Result<Vec<String>, String> {
    let mut tags: Vec<String> = Vec::new();
    for raw in text.split(|c: char| c == ',' || c.is_whitespace()) {
        let tag = raw.trim().trim_start_matches('#');
        if tag.is_empty() {
            continue;
        }
        if tag.chars().count() > 25 {
            return Err(trf!("Â«{tag}Â» supera los 25 caracteres", "â€œ{tag}â€ is longer than 25 characters"));
        }
        if !tag.chars().all(char::is_alphanumeric) {
            return Err(trf!("Â«{tag}Â»: sÃ³lo se admiten letras y nÃºmeros", "â€œ{tag}â€: only letters and numbers are allowed"));
        }
        if !tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            tags.push(tag.to_string());
        }
    }
    if tags.len() > 10 {
        return Err(tr("Twitch admite como mÃ¡ximo 10 etiquetas", "Twitch allows at most 10 tags").into());
    }
    Ok(tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags() {
        assert_eq!(parse_tags("EspaÃ±ol, programacion  #rust,RUST").unwrap(), ["EspaÃ±ol", "programacion", "rust"]);
        assert!(parse_tags("").unwrap().is_empty());
        assert!(parse_tags("c++").is_err());
        assert!(parse_tags(&"a".repeat(26)).is_err());
        assert!(parse_tags("a b c d e f g h i j k").is_err());
    }

    #[test]
    fn channel_json() {
        let json = r#"{"data":[{"broadcaster_id":"1","broadcaster_login":"midudev","broadcaster_name":"midudev",
            "broadcaster_language":"es","game_id":"1469308723","game_name":"Software and Game Development",
            "title":"Hola","delay":0,"tags":["EspaÃ±ol","programacion"],"content_classification_labels":[],
            "is_branded_content":false}]}"#;
        let data: Data<ChannelInfo> = serde_json::from_str(json).unwrap();
        let info = &data.data[0];
        assert_eq!(info.game_name, "Software and Game Development");
        assert_eq!(info.tags, ["EspaÃ±ol", "programacion"]);
    }
}
