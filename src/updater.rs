//! Actualizaciones automáticas de la versión instalada en Windows.
//!
//! Comprueba las releases de GitHub del fork (`mauspancho/midulive`), elige la
//! última versión publicada con instalador de Windows, descarga el instalador
//! de Inno Setup, comprueba su SHA-256 y lo lanza en silencio. La app se cierra
//! antes de instalar y el instalador la vuelve a abrir con `/AUTOSTART=1`.
//!
//! Nunca interrumpe una emisión ni una grabación: la interfaz espera a que
//! terminen antes de pedir la instalación (ver `MainView::poll_update`).

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use crate::i18n::tr;

/// Repositorio del fork donde se publican los instaladores.
#[allow(dead_code)]
pub const REPO: &str = "mauspancho/midulive";
/// Página de releases para abrir en el navegador.
#[allow(dead_code)]
pub const RELEASES_PAGE: &str = "https://github.com/mauspancho/midulive/releases";
const RELEASES_API: &str = "https://api.github.com/repos/mauspancho/midulive/releases?per_page=15";

/// Primera comprobación al abrir la ventana: deja terminar el arranque.
const FIRST_CHECK: Duration = Duration::from_secs(4);
/// Comprobación periódica mientras la app sigue abierta.
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// Si falla una comprobación automática (sin red, GitHub caído…), se reintenta antes.
const CHECK_RETRY: Duration = Duration::from_secs(30 * 60);
/// Margen que se deja pasar con la actualización lista antes de reiniciar sola.
pub const INSTALL_DELAY: Duration = Duration::from_secs(6);

/// Estado del actualizador, compartido entre el hilo de trabajo y la interfaz.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Esta copia no puede actualizarse sola: no es Windows, no está instalada
    /// (p. ej. se ejecuta desde `target/`) o `MIDULIVE_NO_UPDATE` está definida.
    Disabled,
    /// Sin noticias todavía; la próxima comprobación automática sigue en pie.
    #[allow(dead_code)]
    Idle,
    /// Consultando las releases de GitHub.
    Checking,
    /// La versión instalada es la última publicada.
    UpToDate,
    /// Descargando el instalador de una versión nueva.
    Downloading { version: String, downloaded: u64, total: Option<u64> },
    /// Instalador descargado y verificado; listo para lanzarse.
    Ready { version: String, html_url: String, installer: PathBuf },
    /// El instalador ya se lanzó y la app se está cerrando.
    Installing { version: String },
    /// La última comprobación o descarga falló.
    Failed { message: String },
}

impl State {
    /// Si hay una comprobación en curso o una instalación pendiente.
    #[allow(dead_code)]
    pub fn is_busy(&self) -> bool {
        matches!(self, State::Checking | State::Downloading { .. } | State::Installing { .. })
    }
}

enum Command {
    CheckNow,
    #[allow(dead_code)]
    SetAuto(bool),
}

#[allow(dead_code)]
/// Asa del actualizador. Los métodos son baratos y seguros de llamar desde la UI.
pub struct Updater {
    state: Arc<Mutex<State>>,
    /// `None` si el actualizador está desactivado en esta copia.
    commands: Option<crossbeam_channel::Sender<Command>>,
}

#[allow(dead_code)]
impl Updater {
    /// Actualizador inactivo (pruebas y sistemas sin soporte).
    pub fn disabled() -> Self {
        Self { state: Arc::new(Mutex::new(State::Disabled)), commands: None }
    }

    /// Arranca el hilo que comprueba y descarga actualizaciones. En las pruebas
    /// y fuera de una instalación de Windows devuelve un actualizador inactivo.
    pub fn start(auto: bool) -> Self {
        #[cfg(test)]
        {
            let _ = auto;
            Self::disabled()
        }
        #[cfg(not(test))]
        {
            if !supported() {
                return Self::disabled();
            }
            let state = Arc::new(Mutex::new(State::Idle));
            let (tx, rx) = crossbeam_channel::unbounded();
            let shared = state.clone();
            let spawned = std::thread::Builder::new()
                .name("midulive-updater".into())
                .spawn(move || worker(shared, rx, auto));
            match spawned {
                Ok(_) => Self { state, commands: Some(tx) },
                Err(error) => {
                    log::warn!("No se pudo iniciar el actualizador: {error}");
                    Self::disabled()
                }
            }
        }
    }

    /// Estado actual del actualizador.
    pub fn state(&self) -> State {
        self.state.lock().clone()
    }

    /// Fuerza una comprobación (botón «Buscar actualizaciones»).
    pub fn check_now(&self) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(Command::CheckNow);
        }
    }

    /// Activa o pausa las comprobaciones e instalaciones automáticas.
    pub fn set_auto(&self, on: bool) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(Command::SetAuto(on));
        }
    }

    /// Versión, página de la release e instalador listo, si ya se descargó.
    pub fn ready(&self) -> Option<(String, String, PathBuf)> {
        match &*self.state.lock() {
            State::Ready { version, html_url, installer } => Some((version.clone(), html_url.clone(), installer.clone())),
            _ => None,
        }
    }

    /// Pasa de `Ready` a `Installing` antes de cerrar la app para actualizar.
    pub fn mark_installing(&self) {
        let mut state = self.state.lock();
        if let State::Ready { version, .. } = &*state {
            *state = State::Installing { version: version.clone() };
        }
    }

    /// El instalador no se pudo lanzar: se guarda el error para poder reintentar.
    pub fn set_failed(&self, message: String) {
        let mut state = self.state.lock();
        if matches!(*state, State::Ready { .. } | State::Installing { .. }) {
            *state = State::Failed { message };
        }
    }

    /// Estado fijo para las pruebas de interfaz (sin hilo ni red).
    #[cfg(test)]
    pub fn with_state(state: State) -> Self {
        Self { state: Arc::new(Mutex::new(state)), commands: None }
    }
}

/// Solo la copia instalada en Windows puede sustituirse a sí misma: el
/// instalador de Inno Setup deja `unins000.exe` junto al ejecutable.
#[allow(dead_code)]
fn supported() -> bool {
    if !cfg!(target_os = "windows") || std::env::var_os("MIDULIVE_NO_UPDATE").is_some() {
        return false;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("unins000.exe").is_file()))
        .unwrap_or(false)
}

/// Si toca instalar ya una actualización lista: nunca con una emisión o
/// grabación en marcha; sola tras el margen de gracia, o al momento si el
/// usuario pidió instalarla.
pub fn install_due(ready_since: Instant, now: Instant, auto: bool, requested: bool) -> bool {
    requested || (auto && now.saturating_duration_since(ready_since) >= INSTALL_DELAY)
}

#[allow(dead_code)]
fn worker(shared: Arc<Mutex<State>>, rx: crossbeam_channel::Receiver<Command>, mut auto: bool) {
    let mut next_check = Instant::now() + FIRST_CHECK;
    loop {
        let wait = if auto { next_check.saturating_duration_since(Instant::now()) } else { Duration::from_secs(3600) };
        let result = match rx.recv_timeout(wait) {
            Ok(Command::CheckNow) => Some(run_cycle(&shared)),
            Ok(Command::SetAuto(on)) => {
                auto = on;
                if auto {
                    next_check = Instant::now() + Duration::from_secs(2);
                }
                None
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if auto { Some(run_cycle(&shared)) } else { None }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        };
        if let Some(result) = result {
            match result {
                Ok(()) => next_check = Instant::now() + CHECK_EVERY,
                Err(error) => {
                    log::warn!("Actualizador: {error:#}");
                    fail(&shared, format!("{error:#}"));
                    next_check = Instant::now() + CHECK_RETRY;
                }
            }
        }
    }
}

#[allow(dead_code)]
fn fail(shared: &Arc<Mutex<State>>, message: String) {
    let mut state = shared.lock();
    // Un fallo comprobando de nuevo no debe borrar una actualización ya lista.
    if !matches!(*state, State::Ready { .. } | State::Installing { .. }) {
        *state = State::Failed { message };
    }
}

/// Una comprobación completa: consulta la última release, la descarga si hace
/// falta y deja el instalador verificado en `Ready`.
#[allow(dead_code)]
fn run_cycle(shared: &Arc<Mutex<State>>) -> Result<()> {
    {
        let mut state = shared.lock();
        if matches!(*state, State::Installing { .. }) {
            return Ok(());
        }
        if !matches!(*state, State::Ready { .. }) {
            *state = State::Checking;
        }
    }
    let current = Version::current();
    let releases = fetch_releases()?;
    let Some(release) = find_update(&releases, current)? else {
        let mut state = shared.lock();
        if !matches!(*state, State::Ready { .. } | State::Installing { .. }) {
            *state = State::UpToDate;
        }
        return Ok(());
    };
    let dir = updates_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| trf!("No se pudo crear {}", "Could not create {}", dir.display()))?;
    let installer = dir.join(&release.asset_name);
    if !file_matches(&installer, &release.sha256) {
        let _ = std::fs::remove_file(&installer);
        let part = dir.join(format!("{}.part", release.asset_name));
        let _ = std::fs::remove_file(&part);
        {
            let mut state = shared.lock();
            if matches!(*state, State::Installing { .. }) {
                return Ok(());
            }
            *state = State::Downloading { version: release.version.to_string(), downloaded: 0, total: release.size };
        }
        log::info!("Actualizador: descargando Midulive {}", release.version);
        let downloaded = crate::twitch::http::download_file(&release.url, &part, |done, total| {
            let mut state = shared.lock();
            if let State::Downloading { downloaded, total: slot, .. } = &mut *state {
                *downloaded = done;
                *slot = total.or(release.size);
            }
        });
        if let Err(error) = downloaded {
            let _ = std::fs::remove_file(&part);
            return Err(error);
        }
        let actual = sha256_file(&part)?;
        if !actual.eq_ignore_ascii_case(&release.sha256) {
            let _ = std::fs::remove_file(&part);
            bail!("{}", tr("El SHA-256 del instalador no coincide con el publicado", "The installer's SHA-256 does not match the published one"));
        }
        if let Err(error) = std::fs::rename(&part, &installer) {
            let _ = std::fs::remove_file(&part);
            return Err(error).with_context(|| trf!("No se pudo guardar {}", "Could not save {}", installer.display()));
        }
        log::info!("Actualizador: Midulive {} descargado y verificado", release.version);
    }
    cleanup_old(&dir, &release.asset_name);
    let mut state = shared.lock();
    if !matches!(*state, State::Installing { .. }) {
        *state = State::Ready { version: release.version.to_string(), html_url: release.html_url, installer };
    }
    Ok(())
}

// ---------------------------------------------------------------------
// GitHub: releases y versiones
// ---------------------------------------------------------------------

#[derive(Debug, Clone, serde::Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct Asset {
    name: String,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

/// Versión `mayor.menor.parche` tal como la escriben las etiquetas (`v0.3.0-windows`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let core: String = text.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = match parts.next() {
            Some(p) => p.parse().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Self { major, minor, patch })
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("la versión de Cargo.toml es válida")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UpdateRelease {
    version: Version,
    asset_name: String,
    url: String,
    size: Option<u64>,
    sha256: String,
    html_url: String,
}

fn fetch_releases() -> Result<Vec<Release>> {
    let response = crate::twitch::http::request(
        "GET",
        RELEASES_API,
        &[("X-GitHub-Api-Version", "2022-11-28")],
        crate::twitch::http::Body::None,
    )
    .context(tr("No se pudo consultar GitHub", "Could not query GitHub"))?;
    if !response.ok() {
        bail!("{}", trf!("GitHub respondió HTTP {}", "GitHub returned HTTP {}", response.status));
    }
    response.json::<Vec<Release>>().context(tr("Respuesta inesperada de GitHub", "Unexpected response from GitHub"))
}

/// La release más nueva que la versión instalada con instalador para Windows.
fn find_update(releases: &[Release], current: Version) -> Result<Option<UpdateRelease>> {
    let mut candidates: Vec<(Version, &Release)> = releases
        .iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| Version::parse(&r.tag_name).filter(|v| *v > current).map(|v| (v, r)))
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    for (version, release) in candidates {
        let exact = format!("Midulive-{version}-windows-x64-setup.exe");
        let Some(asset) = release
            .assets
            .iter()
            .find(|a| a.name == exact)
            .or_else(|| release.assets.iter().find(|a| is_windows_installer_name(&a.name)))
        else {
            continue;
        };
        let Some(sha256) = asset_sha256(asset, &release.body) else {
            bail!(
                "{}",
                trf!(
                    "La versión {} no publica el SHA-256 del instalador",
                    "Release {} does not publish the installer's SHA-256",
                    version
                )
            );
        };
        return Ok(Some(UpdateRelease {
            version,
            asset_name: asset.name.clone(),
            url: asset.browser_download_url.clone(),
            size: (asset.size > 0).then_some(asset.size),
            sha256,
            html_url: release.html_url.clone(),
        }));
    }
    Ok(None)
}

fn is_windows_installer_name(name: &str) -> bool {
    name.starts_with("Midulive-") && name.ends_with("-windows-x64-setup.exe") && !name.contains(['/', '\\'])
}

/// SHA-256 publicado: primero el `digest` del propio asset que da la API de
/// GitHub (`sha256:<hex>`) y, si no viene, la línea `SHA256: <hex>` de las notas.
fn asset_sha256(asset: &Asset, body: &str) -> Option<String> {
    if let Some(digest) = &asset.digest
        && let Some(hex) = digest.strip_prefix("sha256:")
        && is_sha256_hex(hex)
    {
        return Some(hex.to_ascii_lowercase());
    }
    sha256_from_body(body)
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sha256_from_body(body: &str) -> Option<String> {
    let upper = body.to_ascii_uppercase();
    let mut from = 0;
    while let Some(found) = upper[from..].find("SHA256") {
        let start = from + found + "SHA256".len();
        let tail: String = upper[start..].chars().take(120).collect();
        for token in tail.split(|c: char| !c.is_ascii_hexdigit()) {
            if token.len() == 64 {
                return Some(token.to_ascii_lowercase());
            }
            if token.len() > 64 {
                break;
            }
        }
        from = start;
    }
    None
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path).with_context(|| trf!("No se pudo abrir {}", "Could not open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

#[allow(dead_code)]
fn file_matches(path: &Path, sha256: &str) -> bool {
    path.is_file() && sha256_file(path).is_ok_and(|actual| actual.eq_ignore_ascii_case(sha256))
}

/// Carpeta de instaladores descargados: `%LOCALAPPDATA%\Midulive\Updates`.
#[allow(dead_code)]
fn updates_dir() -> Result<PathBuf> {
    ::platform::system::log_dir()
        .and_then(|logs| logs.parent().map(|base| base.join("Updates")))
        .ok_or_else(|| anyhow!("{}", tr("No se encontró la carpeta de datos local", "Could not find the local data folder")))
}

#[allow(dead_code)]
fn cleanup_old(dir: &Path, keep: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let old_installer = name.starts_with("Midulive-") && (name.ends_with(".exe") || name.ends_with(".part"));
        if old_installer && name != keep && name != format!("{keep}.part") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

// ---------------------------------------------------------------------
// Lanzar el instalador
// ---------------------------------------------------------------------

/// Ejecuta el instalador en silencio. El instalador cierra la app si sigue
/// abierta (Restart Manager), reemplaza los archivos y vuelve a abrir Midulive
/// al terminar (`/AUTOSTART=1`, ver `scripts/windows/midulive.iss`).
pub fn launch_installer(installer: &Path) -> Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    let log = crate::logging::path()
        .and_then(|path| path.parent().map(|dir| dir.join("update.log")))
        .unwrap_or_else(|| std::env::temp_dir().join("midulive-update.log"));
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut cmd = std::process::Command::new(installer);
    cmd.arg("/VERYSILENT")
        .arg("/SUPPRESSMSGBOXES")
        .arg("/NORESTART")
        .arg("/CLOSEAPPLICATIONS")
        .arg("AUTOSTART=1")
        .arg(format!("/LOG=\"{}\"", log.display()));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let child = cmd.spawn().with_context(|| trf!("No se pudo iniciar {}", "Could not start {}", installer.display()))?;
    log::info!("Instalador de la actualización iniciado (PID {})", child.id());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, assets: &[(&str, Option<&str>, &str)], body: &str) -> Release {
        Release {
            tag_name: tag.into(),
            html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
            draft: false,
            prerelease: false,
            body: body.into(),
            assets: assets
                .iter()
                .map(|(name, digest, url)| Asset {
                    name: (*name).into(),
                    browser_download_url: (*url).into(),
                    size: 1234,
                    digest: digest.map(str::to_string),
                })
                .collect(),
        }
    }

    const HASH: &str = "4fd6385c37ec2050fceeb5c06521591fa7e3e573255851b5dca29b414c367b20";
    const ASSET: &str = "Midulive-0.3.0-windows-x64-setup.exe";

    #[test]
    fn parses_release_tags_and_cargo_versions() {
        assert_eq!(Version::parse("v0.3.0-windows"), Some(Version { major: 0, minor: 3, patch: 0 }));
        assert_eq!(Version::parse("0.2.1"), Some(Version { major: 0, minor: 2, patch: 1 }));
        assert_eq!(Version::parse("v1.2"), Some(Version { major: 1, minor: 2, patch: 0 }));
        assert_eq!(Version::parse("basura"), None);
        assert_eq!(Version::parse("0.2.1.4"), None);
        assert!(Version::parse("0.3.0").unwrap() > Version::parse("0.2.9-windows").unwrap());
        assert!(Version::current() >= Version::parse("0.2.1").unwrap());
    }

    #[test]
    fn picks_the_newest_published_windows_installer() {
        let releases = vec![
            release(
                "v0.4.0-windows",
                &[("Midulive-0.4.0-windows-x64-setup.exe", Some(&format!("sha256:{HASH}")), "https://example.invalid/040")],
                "",
            ),
            release(
                "v0.5.0-windows",
                &[("Midulive-0.5.0-windows-x64-setup.exe", None, "https://example.invalid/050")],
                &format!("Notas\n\nSHA256: {}\n", HASH.to_ascii_uppercase()),
            ),
            release(
                "v0.6.0-windows",
                &[("Midulive-0.6.0-macos-arm64.zip", None, "https://example.invalid/mac")],
                "sin instalador de windows",
            ),
            release(
                "v0.8.0-beta-windows",
                &[("Midulive-0.8.0-windows-x64-setup.exe", Some(&format!("sha256:{HASH}")), "https://example.invalid/beta")],
                "",
            ),
        ];
        // La 0.8.0 es preliminar: se marca como prerelease para que se descarte.
        let mut releases = releases;
        releases.iter_mut().find(|r| r.tag_name == "v0.8.0-beta-windows").unwrap().prerelease = true;
        let current = Version::parse("0.3.0").unwrap();
        let update = find_update(&releases, current).unwrap().expect("hay versión nueva");
        // La 0.8.0 es preliminar: se descarta. La 0.6.0 no trae instalador de
        // Windows: se salta. Entre las demás gana la 0.5.0.
        assert_eq!(update.version, Version::parse("0.5.0").unwrap());
        assert_eq!(update.url, "https://example.invalid/050");
        assert_eq!(update.sha256, HASH);
        assert_eq!(update.size, Some(1234));
        assert!(find_update(&releases, Version::parse("0.5.0").unwrap()).unwrap().is_none());
        assert_eq!(find_update(&releases, Version::parse("0.2.1").unwrap()).unwrap().unwrap().version, update.version);
    }

    #[test]
    fn draft_releases_are_ignored() {
        let mut draft = release(
            "v0.9.0-windows",
            &[("Midulive-0.9.0-windows-x64-setup.exe", Some(&format!("sha256:{HASH}")), "https://example.invalid/draft")],
            "",
        );
        draft.draft = true;
        assert!(find_update(&[draft], Version::parse("0.3.0").unwrap()).unwrap().is_none());
    }

    #[test]
    fn a_newer_release_without_checksum_is_an_error_not_a_silent_skip() {
        let releases = vec![release(
            "v0.3.0-windows",
            &[(ASSET, None, "https://example.invalid/x")],
            "notas sin suma",
        )];
        let error = find_update(&releases, Version::parse("0.2.1").unwrap()).unwrap_err();
        assert!(format!("{error:#}").contains("SHA-256"), "{error:#}");
    }

    #[test]
    fn reads_the_checksum_from_the_asset_digest_or_the_notes() {
        let asset = Asset {
            name: ASSET.into(),
            browser_download_url: "https://example.invalid/x".into(),
            size: 1,
            digest: Some(format!("sha256:{}", HASH.to_ascii_uppercase())),
        };
        assert_eq!(asset_sha256(&asset, "SHA256: otra"), Some(HASH.into()));
        let no_digest = Asset { digest: None, ..asset };
        assert_eq!(asset_sha256(&no_digest, &format!("**SHA256:** {HASH}")), Some(HASH.into()));
        assert_eq!(asset_sha256(&no_digest, "nada"), None);
        assert_eq!(asset_sha256(&no_digest, "SHA256: 1234"), None);
        // Un digest con formato raro cae a las notas.
        let bad_digest = Asset { digest: Some("md5:abc".into()), ..no_digest };
        assert_eq!(asset_sha256(&bad_digest, &format!("SHA256: {HASH}")), Some(HASH.into()));
    }

    #[test]
    fn waits_for_idle_and_grace_before_installing_automatically() {
        let start = Instant::now();
        let later = start + INSTALL_DELAY;
        assert!(!install_due(start, start, true, false));
        assert!(!install_due(start, later - Duration::from_millis(1), true, false));
        assert!(install_due(start, later, true, false));
        assert!(!install_due(start, later, false, false), "con las automáticas apagadas no se instala sola");
        assert!(install_due(start, later, false, true), "si el usuario lo pide, se instala al estar inactiva");
        assert!(install_due(start, start, true, true), "el botón instala sin esperar el margen");
    }

    #[test]
    fn recognizes_installer_names() {
        assert!(is_windows_installer_name("Midulive-0.3.0-windows-x64-setup.exe"));
        assert!(!is_windows_installer_name("Midulive-0.3.0-macos-arm64.zip"));
        assert!(!is_windows_installer_name("otra-cosa-windows-x64-setup.exe"));
        assert!(!is_windows_installer_name("Midulive-x/../y-windows-x64-setup.exe"));
    }

    /// `cargo test -p midulive -- --ignored github_release` (necesita red).
    #[test]
    #[ignore]
    fn github_release_is_found_and_downloaded() {
        let releases = fetch_releases().expect("releases de GitHub");
        let update = find_update(&releases, Version { major: 0, minor: 0, patch: 0 })
            .expect("consulta válida")
            .expect("alguna release con instalador");
        println!("última: {} -> {} ({})", update.version, update.url, update.sha256);
        let dir = std::env::temp_dir().join("midulive-updater-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(&update.asset_name);
        let mut seen = 0u64;
        crate::twitch::http::download_file(&update.url, &file, |done, total| {
            seen = done;
            if let Some(total) = total {
                assert!(done <= total);
            }
        })
        .expect("descarga");
        assert!(seen > 0);
        assert_eq!(sha256_file(&file).unwrap(), update.sha256);
        let mut magic = [0u8; 2];
        std::io::Read::read_exact(&mut std::fs::File::open(&file).unwrap(), &mut magic).unwrap();
        assert_eq!(&magic, b"MZ", "el instalador es un ejecutable de Windows");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
