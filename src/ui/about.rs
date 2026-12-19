//! Ventana «Acerca de Midulive»: versión, copyright, licencia y enlaces.
//!
//! Son los avisos legales que pide la GPL-3.0 a una app con interfaz (sección 0,
//! «Appropriate Legal Notices»): el copyright, que no hay garantía, que se puede
//! redistribuir con esa licencia y cómo leerla. Aquí va también la atribución que
//! exigen los términos adicionales de `NOTICE.md` a quien parta de Midulive.

use std::sync::Arc;

use crate::i18n::tr;
use crate::ui::format_bytes;
use crate::updater::State;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

const REPO: &str = "https://github.com/midudev/midulive";

pub fn open(window: &mut Window, cx: &mut App, state: State) {
    if window.has_active_dialog(cx) {
        return;
    }
    let state = Arc::new(state);
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog.w(px(480.)).child(body(cx, &state))
    });
}

fn body(cx: &App, state: &State) -> Div {
    let theme = cx.theme();
    let link = |id: &'static str, label: &'static str, url: String| {
        Button::new(id)
            .xsmall()
            .ghost()
            .icon(IconName::ExternalLink)
            .label(label)
            .on_click(move |_, _, cx| cx.open_url(&url))
    };

    let estado: SharedString = match state {
        State::Disabled => tr("Actualizaciones desactivadas", "Updates disabled").into(),
        State::Idle => tr("Sin comprobar aún", "Not checked yet").into(),
        State::Checking => tr("Comprobando actualizaciones…", "Checking for updates…").into(),
        State::UpToDate => tr("Sin actualizaciones disponibles", "No updates available").into(),
        State::Downloading { version, downloaded, total } => {
            let total_txt = total.map_or_else(|| "".into(), |t| format!(" de {t}"));
            crate::trf!(
                "Descargando {version} ({desc}{total})",
                "Downloading {version} ({desc}{total})",
                version = version,
                desc = format_bytes(*downloaded),
                total = total_txt
            )
            .into()
        }
        State::Ready { version, .. } => {
            crate::trf!("Listo para instalar {version}", "Ready to install {version}", version = version).into()
        }
        State::Installing { version } => {
            crate::trf!("Instalando {version}…", "Installing {version}…", version = version).into()
        }
        State::Failed { message } => crate::trf!("Error: {message}", "Error: {message}", message = message).into(),
    };

    v_flex()
        .gap_3()
        .items_center()
        .text_center()
        .pb_2()
        .child(
            v_flex()
                .items_center()
                .child(div().text_lg().font_semibold().child("Midulive"))
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(crate::trf!(
                            "Versión {} · por midudev",
                            "Version {} · by midudev",
                            env!("CARGO_PKG_VERSION")
                        )),
                ),
        )
        .child(div().text_sm().child("Copyright © 2026 Miguel Ángel Durán (midudev)"))
        .child(
            div().text_xs().text_color(theme.muted_foreground).child(tr(
                "Software libre: puedes redistribuirlo y modificarlo según la GNU General Public License versión 3, \
                 con los términos adicionales de atribución y marca de NOTICE.md. Se ofrece SIN NINGUNA GARANTÍA.",
                "Free software: you can redistribute and modify it under the GNU General Public License version 3, \
                 with the additional attribution and trademark terms in NOTICE.md. It comes with ABSOLUTELY NO WARRANTY.",
            ))
        )
        .child(
            v_flex()
                .gap_1()
                .child(div().text_sm().font_semibold().child(tr("Actualizaciones", "Updates")))
                .child(div().text_xs().text_color(theme.muted_foreground).child(estado))
        )
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .justify_center()
                .child(link("about-source", tr("Código fuente", "Source code"), REPO.into()))
                .child(link("about-license", tr("Licencia", "License"), format!("{REPO}/blob/main/LICENSE")))
                .child(link(
                    "about-notice",
                    tr("Términos adicionales", "Additional terms"),
                    format!("{REPO}/blob/main/NOTICE.md"),
                ))
                .child(link(
                    "about-third-party",
                    tr("Licencias de terceros", "Third-party licenses"),
                    format!("{REPO}/blob/main/THIRD_PARTY_LICENSES.md"),
                ))
        )
        .child(
            v_flex()
                .gap_1p5()
                .child(
                    Button::new("about-check-updates")
                        .label(tr("Buscar actualizaciones", "Check for updates"))
                        .icon(IconName::RefreshCw)
                        .on_action(|_: &super::CheckUpdates, _, cx| {}),
                )
                .when(
                    matches!(state, State::Ready { .. }),
                    |el| {
                        el.child(
                            Button::new("about-install-update")
                                .label(tr("Reiniciar e instalar", "Restart and install"))
                                .on_action(|_: &super::InstallUpdate, _, cx| {}),
                        )
                    },
                )
        )
}
