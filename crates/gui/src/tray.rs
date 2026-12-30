//! System tray icon (StatusNotifierItem), shown while background sync runs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::{gdk_pixbuf, gio, glib};
use ksni::menu::StandardItem;
use ksni::{MenuItem, ToolTip, TrayMethods};
use revolution_drive_adapter_dbus::{HostStatus, STATE_PAUSED, STATE_SYNCING};
use revolution_drive_composition::host::SyncHost;
use revolution_drive_i18n::Localizer;
use tokio::sync::mpsc;

use crate::ctx::runtime;
use crate::{
    APP_ID,
    notifications::{Badge, CATEGORY_COUNT},
};
use revolution_drive_composition::problems::{Category, title as issue_title};

/// The project's tray icon, drawn in its own color while idle or syncing.
const ICON: &str = include_str!("../../../data/icons/tray.svg");
const ICON_COLOR: &str = "#38BDF8";
const PAUSED_COLOR: &str = "#9CA3AF";
#[cfg(test)]
const PROBLEM_COLOR: &str = "#F59E0B";
/// Sizes offered to the panel, which picks the closest.
const ICON_SIZES: [i32; 6] = [16, 22, 24, 32, 48, 64];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Symbol {
    Normal,
    Sync,
    Paused,
    Offline,
    Warning,
    Decision,
    Critical,
    Mass,
}
fn symbol(badge: Badge, state: &str) -> Symbol {
    match badge.0 {
        Some(Category::Mass) => Symbol::Mass,
        Some(Category::SignIn | Category::Storage | Category::Schedule | Category::Mount) => {
            Symbol::Critical
        }
        Some(Category::Conflict | Category::Deletions) => Symbol::Decision,
        Some(Category::Transfer | Category::Unconfirmed | Category::Download) => Symbol::Warning,
        Some(Category::Offline) => Symbol::Offline,
        _ if state == STATE_PAUSED => Symbol::Paused,
        _ if state == STATE_SYNCING => Symbol::Sync,
        _ => Symbol::Normal,
    }
}
impl Symbol {
    fn fallback(self) -> &'static str {
        match self {
            Self::Sync => "emblem-synchronizing-symbolic",
            Self::Paused => "media-playback-pause-symbolic",
            Self::Offline => "network-offline-symbolic",
            Self::Mass | Self::Critical => "dialog-error-symbolic",
            Self::Warning | Self::Decision => "dialog-warning-symbolic",
            Self::Normal => "folder-remote-symbolic",
        }
    }
}

struct Icons(Vec<Vec<ksni::Icon>>);
impl Icons {
    fn render() -> Self {
        use Symbol::*;
        Self(
            [
                Normal, Sync, Paused, Offline, Warning, Decision, Critical, Mass,
            ]
            .map(paint)
            .into(),
        )
    }
}
fn paint(symbol: Symbol) -> Vec<ksni::Icon> {
    let fill = match symbol {
        Symbol::Mass | Symbol::Critical => "#ff5045",
        Symbol::Decision => "#ff8c19",
        Symbol::Warning => "#ffe047",
        _ => "#ffffff",
    };
    let shape = if symbol == Symbol::Mass {
        r#"<path d="M17.5 9.5 24 23H11Z"/>"#
    } else {
        r#"<circle cx="17.5" cy="17.5" r="6"/>"#
    };
    let mark = match symbol {
        Symbol::Normal => return render(ICON_COLOR),
        Symbol::Offline => return render(PAUSED_COLOR),
        Symbol::Paused => r#"<path d="M14.4 14h2.3v7h-2.3zM18.3 14h2.3v7h-2.3z"/>"#,
        Symbol::Sync => {
            r#"<path d="M13.5 17a4 4 0 0 1 7-2v-2h1v4h-4v-1.6h1a2.6 2.6 0 0 0-3.5 1.6zM21.5 18a4 4 0 0 1-7 2v2h-1v-4h4v1.6h-1A2.6 2.6 0 0 0 20 18z"/>"#
        }
        _ => r#"<path d="M16.15 13.5h2.7l-.35 5h-2zM16.3 19.5h2.4v2h-2.4z"/>"#,
    };
    let overlay = format!(
        r##"<g fill="{fill}" stroke="#101720" stroke-width="1">{shape}</g><g fill="#101720">{mark}</g></svg>"##
    );
    rasterize(ICON.replace("</svg>", &overlay))
}
fn render(color: &str) -> Vec<ksni::Icon> {
    rasterize(ICON.replace(ICON_COLOR, color))
}
fn rasterize(svg: String) -> Vec<ksni::Icon> {
    let svg = glib::Bytes::from_owned(svg.into_bytes());
    ICON_SIZES
        .iter()
        .filter_map(|&size| {
            let stream = gio::MemoryInputStream::from_bytes(&svg);
            let pixbuf = gdk_pixbuf::Pixbuf::from_stream_at_scale(
                &stream,
                size,
                size,
                true,
                gio::Cancellable::NONE,
            )
            .ok()?;
            Some(to_argb(&pixbuf))
        })
        .collect()
}

/// RGBA rows (with padding) to the ARGB32, network byte order, that
/// StatusNotifierItem expects.
fn to_argb(pixbuf: &gdk_pixbuf::Pixbuf) -> ksni::Icon {
    let (width, height) = (pixbuf.width(), pixbuf.height());
    let channels = usize::try_from(pixbuf.n_channels()).unwrap_or(4);
    let stride = usize::try_from(pixbuf.rowstride()).unwrap_or(0);
    let bytes = pixbuf.read_pixel_bytes();
    let mut data = Vec::with_capacity(usize::try_from(width * height * 4).unwrap_or(0));
    for row in 0..usize::try_from(height).unwrap_or(0) {
        for column in 0..usize::try_from(width).unwrap_or(0) {
            let at = row * stride + column * channels;
            let Some(pixel) = bytes.get(at..at + channels) else {
                break;
            };
            let alpha = if channels == 4 { pixel[3] } else { u8::MAX };
            data.extend_from_slice(&[alpha, pixel[0], pixel[1], pixel[2]]);
        }
    }
    ksni::Icon {
        width,
        height,
        data,
    }
}

/// Tray requests that must run on the GTK main thread.
pub enum TrayAction {
    Open,
    Problems,
    Quit,
}

struct Tray {
    i18n: Localizer,
    host: Option<Arc<SyncHost>>,
    status: HostStatus,
    actions: mpsc::UnboundedSender<TrayAction>,
    icons: Icons,
    badge: Badge,
    shown: Shown,
}

impl Tray {
    fn pixmap(&self) -> &[ksni::Icon] {
        &self.icons.0[symbol(self.badge, &self.status.state) as usize]
    }
    fn summary(&self) -> String {
        let current = match self.status.state.as_str() {
            _ if self.badge.0 == Some(Category::Mass) => "mass-held",
            revolution_drive_adapter_dbus::STATE_WAITING => "sync-part-delayed",
            STATE_SYNCING => "tray-active",
            STATE_PAUSED => "status-paused",
            _ => "status-up-to-date",
        };
        // Desktop surfaces must never inherit the account or error details
        // included in the full CLI status.
        let activity = || {
            if current == "sync-part-delayed" {
                self.i18n
                    .tr_args(current, [("count", self.status.files_total.into())])
            } else {
                self.i18n.tr(current)
            }
        };
        match self.badge.0 {
            Some(category) => {
                let count = |kind| {
                    format!(
                        "{} ({})",
                        self.i18n.tr(issue_title(kind)),
                        self.badge.1[kind as usize]
                    )
                };
                let mut text = count(category);
                for kind in [
                    Category::Mass,
                    Category::Schedule,
                    Category::Mount,
                    Category::Storage,
                    Category::SignIn,
                    Category::Deletions,
                    Category::Conflict,
                    Category::Download,
                    Category::Unconfirmed,
                    Category::Transfer,
                    Category::Offline,
                    Category::Pending,
                ] {
                    if kind != category && self.badge.1[kind as usize] > 0 {
                        text.push_str(&format!(" · {}", count(kind)))
                    }
                }
                if current != "status-up-to-date" {
                    text.push_str(&format!(" · {}", activity()))
                }
                text
            }
            None => activity(),
        }
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        APP_ID.into()
    }

    fn title(&self) -> String {
        self.i18n.tr("app-name")
    }

    /// Only if the project's icon could not be drawn.
    fn icon_name(&self) -> String {
        if !self.pixmap().is_empty() {
            return String::new();
        }
        symbol(self.badge, &self.status.state).fallback().into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.pixmap().to_vec()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.i18n.tr("app-name"),
            description: self.summary(),
            ..ToolTip::default()
        }
    }

    /// Left click opens the window.
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.actions.send(TrayAction::Open);
    }

    fn watcher_online(&self) {
        self.shown.set(true);
    }

    /// Keeps waiting: the panel may come back (or its extension be enabled).
    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.shown.set(false);
        true
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let i18n = &self.i18n;
        let status = self.summary();
        let mut items: Vec<MenuItem<Self>> = status
            .lines()
            .map(|line| {
                StandardItem {
                    label: line.replace('_', "__"),
                    enabled: false,
                    ..StandardItem::default()
                }
                .into()
            })
            .collect();
        items.push(
            StandardItem {
                label: self.i18n.tr("problems-title"),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.send(TrayAction::Problems);
                }),
                ..StandardItem::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: i18n.tr("tray-open"),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.send(TrayAction::Open);
                }),
                ..StandardItem::default()
            }
            .into(),
        );
        if self.host.is_some() && self.badge.0 != Some(Category::Mass) {
            items.push(
                StandardItem {
                    label: i18n.tr("tray-sync-now"),
                    enabled: self.status.state != STATE_SYNCING,
                    activate: Box::new(|t: &mut Self| {
                        if let Some(h) = &t.host {
                            h.sync_now()
                        }
                    }),
                    ..StandardItem::default()
                }
                .into(),
            );
            let paused = self.status.state == STATE_PAUSED;
            items.push(
                StandardItem {
                    label: i18n.tr(if paused { "tray-resume" } else { "tray-pause" }),
                    activate: Box::new(move |t: &mut Self| {
                        let Some(host) = &t.host else { return };
                        if paused {
                            host.resume();
                        } else {
                            host.pause();
                        }
                    }),
                    ..StandardItem::default()
                }
                .into(),
            );
        }
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: i18n.tr("tray-quit"),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.send(TrayAction::Quit);
                }),
                ..StandardItem::default()
            }
            .into(),
        );
        items
    }
}

/// The tray icon's requests, and whether a panel shows it.
pub struct TrayIcon {
    pub actions: mpsc::UnboundedReceiver<TrayAction>,
    pub shown: Shown,
}

/// Whether a panel shows the tray icon right now: not on desktops without a
/// StatusNotifierItem host, like GNOME without the AppIndicator extension.
#[derive(Clone)]
pub struct Shown(Arc<AtomicBool>);

impl Shown {
    pub fn get(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn set(&self, shown: bool) {
        self.0.store(shown, Ordering::Relaxed);
    }
}

/// Shows the tray icon and keeps it in step with the host's status. If no
/// panel shows tray icons yet, it appears once one does. `None` only if the
/// session bus failed.
pub fn start(
    i18n: Localizer,
    host: Arc<SyncHost>,
    mut badge: tokio::sync::watch::Receiver<Badge>,
) -> Option<TrayIcon> {
    let (actions, receiver) = mpsc::unbounded_channel();
    let mut status = host.status();
    let shown = Shown(Arc::new(AtomicBool::new(true)));
    let tray = Tray {
        i18n,
        status: status.borrow().clone(),
        host: Some(host),
        actions,
        icons: Icons::render(),
        badge: *badge.borrow(),
        shown: shown.clone(),
    };
    // A sandbox may not own the item's well-known name; watchers accept the
    // unique connection name instead.
    let handle = runtime()
        .block_on(
            tray.disable_dbus_name(ashpd::is_sandboxed())
                .assume_sni_available(true)
                .spawn(),
        )
        .ok()?;
    runtime().spawn(async move {
        loop {
            tokio::select! {
                changed=status.changed()=>if changed.is_err(){break},
                changed=badge.changed()=>if changed.is_err(){break},
            }
            let current = status.borrow_and_update().clone();
            let severity = *badge.borrow_and_update();
            if handle
                .update(|tray| {
                    tray.status = current;
                    tray.badge = severity;
                })
                .await
                .is_none()
            {
                return; // Tray gone.
            }
        }
    });
    Some(TrayIcon {
        actions: receiver,
        shown,
    })
}

pub fn incident(app: &adw::Application, i18n: Localizer) {
    use adw::prelude::*;
    let (actions, mut events) = mpsc::unbounded_channel();
    let tray = Tray {
        i18n,
        status: HostStatus {
            state: STATE_PAUSED.into(),
            ..Default::default()
        },
        host: None,
        actions,
        icons: Icons::render(),
        badge: (Some(Category::Mass), {
            let mut counts = [0; CATEGORY_COUNT];
            counts[Category::Mass as usize] = 1;
            counts
        }),
        shown: Shown(Arc::new(AtomicBool::new(true))),
    };
    let Ok(handle) = runtime().block_on(
        tray.disable_dbus_name(ashpd::is_sandboxed())
            .assume_sni_available(true)
            .spawn(),
    ) else {
        return;
    };
    let weak = app.downgrade();
    glib::spawn_future_local(async move {
        let _keep = handle;
        while let Some(action) = events.recv().await {
            let Some(app) = weak.upgrade() else { break };
            match action {
                TrayAction::Quit => app.quit(),
                TrayAction::Open | TrayAction::Problems => app.activate(),
            }
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_summary_keeps_counts_and_omits_account_errors() {
        for language in ["en-US", "pl", "es", "pt-BR"] {
            let i18n = Localizer::new(language);
            let mut counts = [0; CATEGORY_COUNT];
            counts[Category::Offline as usize] = 2;
            let tray = Tray {
                i18n,
                host: None,
                status: HostStatus {
                    state: revolution_drive_adapter_dbus::STATE_WAITING.into(),
                    files_total: 37,
                    account: "private@example.invalid".into(),
                    errors: vec![("private@example.invalid".into(), "secret detail".into())],
                    ..Default::default()
                },
                actions: mpsc::unbounded_channel().0,
                icons: Icons::render(),
                badge: (Some(Category::Offline), counts),
                shown: Shown(Arc::new(AtomicBool::new(true))),
            };
            let summary = tray.summary();
            assert!(summary.contains("37") && summary.contains("(2)"));
            assert!(summary.contains(&tray.i18n.tr(issue_title(Category::Offline))));
            assert!(!summary.contains("private") && !summary.contains("secret"));
        }
    }

    #[test]
    fn overlays_override_activity_at_panel_sizes() {
        let icons = Icons::render();
        let languages = ["pl", "en-US", "es", "pt-BR"].map(Localizer::new);
        for (kind, expected) in [
            (Category::Mass, Symbol::Mass),
            (Category::Transfer, Symbol::Warning),
            (Category::Unconfirmed, Symbol::Warning),
            (Category::Deletions, Symbol::Decision),
            (Category::Conflict, Symbol::Decision),
            (Category::Schedule, Symbol::Critical),
            (Category::Storage, Symbol::Critical),
            (Category::Mount, Symbol::Critical),
            (Category::Offline, Symbol::Offline),
        ] {
            for state in [STATE_PAUSED, STATE_SYNCING, ""] {
                let actual = symbol((Some(kind), [200; CATEGORY_COUNT]), state);
                assert_eq!(actual, expected);
                assert_ne!(actual.fallback(), Symbol::Normal.fallback());
                for language in &languages {
                    assert_ne!(language.tr(issue_title(kind)), issue_title(kind))
                }
            }
        }
        for (n, size) in ICON_SIZES.iter().enumerate() {
            let mut seen = std::collections::BTreeSet::new();
            for state in &icons.0 {
                assert_eq!(state[n].width, *size);
                assert!(seen.insert(&state[n].data));
            }
        }
    }

    #[test]
    fn the_icon_is_drawn_in_each_color() {
        let normal = render(ICON_COLOR);
        assert_eq!(normal.len(), ICON_SIZES.len());
        let icon = normal.iter().find(|i| i.width == 24).unwrap();
        assert_eq!(icon.data.len(), 24 * 24 * 4);
        // Some pixel is opaque and sky blue (#38BDF8), in ARGB order.
        assert!(
            icon.data
                .chunks(4)
                .any(|p| p[0] == 255 && (p[1], p[2], p[3]) == (0x38, 0xBD, 0xF8))
        );
        assert_ne!(render(PROBLEM_COLOR)[0].data, normal[0].data);
    }
}
