//! `revolution-drive-gui`: GTK4 + libadwaita interface, living in the system tray
//! while it keeps accounts in sync.
//!
//! GTK runs on the main thread; use cases and background sync run on a Tokio
//! runtime (see [`ctx::runtime`]) and their results come back to the main thread.

mod account_page;
mod accounts_page;
mod autostart;
mod ctx;
mod diagnostics;
mod folders_page;
mod notifications;
mod offline_page;
mod preferences;
mod trash_page;
mod tray;

use std::cell::Cell;
use std::sync::Arc;

use adw::prelude::*;
use gtk::glib;
use revolution_drive_composition::host::{StartError, SyncHost};
use revolution_drive_composition::recovery::{Choice, choice_effect};
use revolution_drive_composition::{LocalServices, Services};
use revolution_drive_i18n::Localizer;

const APP_ID: &str = "io.github.kasiol67.RevolutionDrive";

fn main() -> glib::ExitCode {
    // GtkApplication adds the resources' `icons/` folder to the icon theme,
    // so the app icon is found without being installed.
    gtk::gio::resources_register_include!("revolution-drive.gresource")
        .expect("embedded resources are valid");
    let hidden = std::env::args().any(|arg| arg == autostart::BACKGROUND_FLAG);
    let app = adw::Application::builder().application_id(APP_ID).build();
    notifications::register(&app);
    diagnostics::register(&app);
    if std::env::args().any(|arg| arg == "--gapplication-service") {
        app.set_flags(gtk::gio::ApplicationFlags::IS_SERVICE);
    }
    // Only the first activation may start hidden; later ones (launching the
    // app again, clicking the tray icon) show the window.
    let first = Cell::new(true);
    app.connect_activate(move |app| activate(app, first.replace(false) && hidden));
    // GApplication would reject our own flag.
    app.run_with_args::<&str>(&[])
}

fn activate(app: &adw::Application, hidden: bool) {
    if let Some(window) = app
        .windows()
        .into_iter()
        .find(|w| !matches!(w.widget_name().as_str(), "problem-view" | "diagnostics"))
    {
        window.present();
        return;
    }

    let i18n = Localizer::from_system();
    gtk::Window::set_default_icon_name(APP_ID);
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(i18n.tr("app-name"))
        .default_width(640)
        .default_height(620)
        .build();

    if LocalServices::first_setup() {
        if hidden {
            window.close();
            return;
        }
        let button = gtk::Button::with_label(&i18n.tr("profile-create"));
        button.set_halign(gtk::Align::Center);
        let page = adw::StatusPage::builder()
            .title(i18n.tr("app-name"))
            .description(i18n.tr("profile-needed"))
            .child(&button)
            .build();
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&page));
        window.set_content(Some(&toolbar));
        let weak = window.downgrade();
        let application = app.downgrade();
        button.connect_clicked(move |button| {
            button.set_sensitive(false);
            let language = i18n.clone();
            let (weak, application) = (weak.clone(), application.clone());
            ctx::spawn(
                async move { LocalServices::initialize(&language) },
                move |result| {
                    if let (Some(window), Some(app)) = (weak.upgrade(), application.upgrade()) {
                        match result {
                            Err(e) => show_error(&window, &e),
                            Ok(()) => {
                                window.close();
                                activate(&app, false);
                            }
                        }
                    }
                },
            );
        });
        window.present();
        return;
    }
    // May show the system prompt to unlock the keyring.
    let services = match ctx::runtime().block_on(Services::new(&i18n)) {
        Ok(services) => Arc::new(services),
        Err(message)
            if revolution_drive_composition::recovery::Session::available()
                || revolution_drive_composition::recovery::Session::needs_setup() =>
        {
            show_review(&window, &i18n, &message, None);
            if let Some(warning) = LocalServices::incident_warning(&i18n, None) {
                show_incident(app, &i18n, &warning);
                notifications::startup_incident(app, &i18n);
                tray::incident(app, i18n);
            }
            return;
        }
        Err(message) => {
            if let Some(warning) = LocalServices::incident_warning(&i18n, None) {
                window.close();
                show_incident(app, &i18n, &warning);
                notifications::startup_incident(app, &i18n);
                tray::incident(app, i18n);
            } else if hidden {
                window.close();
            } else {
                show_error(&window, &message)
            }
            return;
        }
    };
    let host = ctx::runtime().block_on(SyncHost::start(
        services.clone(),
        i18n.clone(),
        Box::new(|_| {}),
        Box::new(|_| {}),
    ));
    let badge = notifications::monitor(app, services.clone(), i18n.clone());
    let show = gtk::gio::SimpleAction::new("show-window", None);
    let shown = window.downgrade();
    show.connect_activate(move |_, _| {
        if let Some(window) = shown.upgrade() {
            window.present();
        }
    });
    app.add_action(&show);
    let quit = gtk::gio::SimpleAction::new("quit", None);
    let quitting = app.downgrade();
    quit.connect_activate(move |_, _| {
        if let Some(app) = quitting.upgrade() {
            app.quit();
        }
    });
    app.add_action(&quit);
    app.set_accels_for_action("app.quit", &["<Control>q"]);

    let nav = adw::NavigationView::new();
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&nav));
    window.set_content(Some(&toasts));
    let ctx = ctx::Ctx::new(i18n.clone(), services, &nav, &toasts);
    nav.add(&accounts_page::build(&ctx));

    let host = host.map(Arc::new);
    if let Ok(host) = &host {
        // However the app ends, streamed folders are unmounted first; a
        // process that exits without that leaves them dead ("not connected").
        let stopping = host.clone();
        app.connect_shutdown(move |_| ctx::runtime().block_on(stopping.shutdown()));
        // Ending the session sends SIGTERM: quit the normal way.
        let (terminated, mut on_terminate) = tokio::sync::mpsc::unbounded_channel::<()>();
        ctx::runtime().spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            // SIGTERM ends the session; SIGINT is Ctrl+C in the terminal
            // that started the app.
            let (Ok(mut term), Ok(mut int)) = (
                signal(SignalKind::terminate()),
                signal(SignalKind::interrupt()),
            ) else {
                return;
            };
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
            let _ = terminated.send(());
        });
        let quitting = app.downgrade();
        glib::spawn_future_local(async move {
            if on_terminate.recv().await.is_some()
                && let Some(app) = quitting.upgrade()
            {
                app.quit();
            }
        });
    }
    let hosting = host.is_ok();
    let tray = match host {
        Ok(host) => tray::start(i18n, host, badge),
        Err(StartError::AlreadyRunning) => {
            ctx.toast(&ctx.i18n.tr("gui-host-elsewhere"));
            None
        }
        Err(StartError::Bus(details)) => {
            ctx.toast(
                &ctx.i18n
                    .tr_args("error-dbus", [("details", details.into())]),
            );
            None
        }
    };
    if !hosting {
        if hidden {
            window.close()
        } else {
            window.present()
        }
        return;
    }
    // This process runs background sync, so closing the window leaves it
    // running, tray icon or not. Without one, launching the app again shows
    // the window, and Quit in its menu stops syncing.
    std::mem::forget(app.hold());
    window.set_hide_on_close(true);
    let shown = tray.as_ref().map(|tray| tray.shown.clone());
    let (told, app_ref, i18n) = (Cell::new(false), app.downgrade(), ctx.i18n.clone());
    window.connect_close_request(move |_| {
        if ctx
            .services
            .local
            .get_settings()
            .execute()
            .is_ok_and(|s| s.notifications)
            && !shown.as_ref().is_some_and(tray::Shown::get)
            && !told.replace(true)
            && let Some(app) = app_ref.upgrade()
        {
            notifications::send_still_running(&app, &i18n);
        }
        glib::Propagation::Proceed
    });
    if let Some(mut tray) = tray {
        let (app, window_ref) = (app.clone(), window.downgrade());
        glib::spawn_future_local(async move {
            while let Some(action) = tray.actions.recv().await {
                match action {
                    tray::TrayAction::Open => {
                        if let Some(window) = window_ref.upgrade() {
                            window.present();
                        }
                    }
                    tray::TrayAction::Problems => {
                        gtk::gio::prelude::ActionGroupExt::activate_action(&app, "problems", None)
                    }
                    tray::TrayAction::Quit => app.quit(),
                }
            }
        });
    }
    if !hidden {
        window.present();
    }
}

fn show_review(
    window: &adw::ApplicationWindow,
    i18n: &Localizer,
    message: &str,
    session: Option<revolution_drive_composition::recovery::Session>,
) {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    let actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
    actions.set_halign(gtk::Align::Center);
    let keep = gtk::Button::with_label(&i18n.tr("recovery-keep"));
    let weak = window.downgrade();
    keep.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            window.close()
        }
    });
    actions.append(&keep);
    actions.append(&diagnostics::button(i18n));
    if revolution_drive_composition::recovery::Session::needs_setup() {
        return show_setup(window, i18n, message);
    }
    let run = gtk::Button::with_label(&i18n.tr("analysis-run"));
    let weak = window.downgrade();
    let language = i18n.clone();
    let group = actions.downgrade();
    run.connect_clicked(move |_| {
        if let Some(actions) = group.upgrade() {
            actions.set_sensitive(false)
        }
        let weak = weak.clone();
        let view = language.clone();
        let worker = view.clone();
        ctx::spawn(
            async move { revolution_drive_composition::recovery::Session::analyze(&worker).await },
            move |result| {
                if let Some(window) = weak.upgrade() {
                    match result {
                        Ok(review) => {
                            show_review(&window, &view, &review.details(&view), Some(review))
                        }
                        Err(error) => show_review(&window, &view, &error, None),
                    }
                }
            },
        );
    });
    actions.append(&run);
    let rescan = gtk::Button::with_label(&i18n.tr("diag-rescan"));
    let owner = window.downgrade();
    let language = i18n.clone();
    rescan.connect_clicked(move |b| {
        b.set_sensitive(false);
        let lang = language.clone();
        let worker = lang.clone();
        let weak = owner.clone();
        ctx::spawn(
            async move { revolution_drive_composition::recovery::Session::redetect(&worker) },
            move |result| {
                if let Some(w) = weak.upgrade() {
                    show_review(
                        &w,
                        &lang,
                        &result.err().unwrap_or_else(|| lang.tr("recovery-paused")),
                        None,
                    )
                }
            },
        );
    });
    actions.append(&rescan);
    if let Some(review) = session {
        let ready = review.ready();
        let other = review.other_hold();
        let review = std::rc::Rc::new(std::cell::RefCell::new(Some(review)));
        let accept = gtk::Button::with_label(&i18n.tr(if other {
            "diag-held"
        } else {
            "recovery-approve"
        }));
        accept.set_tooltip_text(Some(&i18n.tr("diag-require")));
        actions.append(
            &gtk::Label::builder()
                .label(i18n.tr("diag-require"))
                .wrap(true)
                .build(),
        );
        accept.set_sensitive(ready);
        let summary = FinalSummary::new(i18n);
        if let Some(current) = review.borrow().as_ref() {
            summary.update(current, i18n)
        }
        review_rows(&actions, i18n, &review, &accept, &summary);
        let session = review.clone();
        let target = accept.downgrade();
        actions.append(&summary.panel);
        actions.append(&summary.ack);
        summary.ack.connect_clicked(move |button| {
            if !button.is_sensitive() {
                return;
            }
            let mut slot = session.borrow_mut();
            let Some(current) = slot.as_mut() else { return };
            current.acknowledge();
            if let Some(target) = target.upgrade() {
                target.set_sensitive(current.ready())
            }
        });
        let once = review;

        let weak = window.downgrade();
        let group = actions.downgrade();
        let language = i18n.clone();
        accept.connect_clicked(move |_| {
            let Some(review) = once.take() else { return };
            if let Some(actions) = group.upgrade() {
                actions.set_sensitive(false)
            }
            let weak = weak.clone();
            let view = language.clone();
            let worker = view.clone();
            ctx::spawn(
                async move { review.approve(&worker).await },
                move |result| {
                    if let Some(window) = weak.upgrade() {
                        match result {
                            Ok(Some(hold)) => {
                                let message = format!("{}\n{hold}", view.tr("diag-approved"));
                                let layout = adw::ToolbarView::new();
                                layout.add_top_bar(&adw::HeaderBar::new());
                                layout.set_content(Some(
                                    &adw::StatusPage::builder()
                                        .title(view.tr("app-name"))
                                        .description(glib::markup_escape_text(&message))
                                        .child(&diagnostics::button(&view))
                                        .build(),
                                ));
                                window.set_content(Some(&layout));
                            }
                            Ok(None) => {
                                if let Some(app) = window
                                    .application()
                                    .and_then(|a| a.downcast::<adw::Application>().ok())
                                {
                                    window.close();
                                    activate(&app, false);
                                }
                            }
                            Err(error) => show_review(&window, &view, &error, None),
                        }
                    }
                },
            );
        });
        actions.append(&accept);
    }
    let page = adw::StatusPage::builder()
        .title(i18n.tr("app-name"))
        .description(glib::markup_escape_text(message))
        .child(&actions)
        .build();
    toolbar.set_content(Some(&page));
    window.set_content(Some(&toolbar));
    window.set_default_widget(Some(&keep));
    window.present();
    keep.grab_focus();
}

fn incident_details(lang: &Localizer, message: &str) -> gtk::Expander {
    let detail = gtk::Expander::new(Some(&lang.tr("mass-details")));
    detail.set_child(Some(
        &gtk::Label::builder()
            .label(message)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .xalign(0.0)
            .build(),
    ));
    detail
}

fn show_incident(app: &adw::Application, lang: &Localizer, message: &str) {
    let window = app
        .windows()
        .into_iter()
        .find(|w| w.widget_name() == "mass-incident")
        .and_then(|w| w.downcast::<adw::ApplicationWindow>().ok())
        .unwrap_or_else(|| {
            adw::ApplicationWindow::builder()
                .application(app)
                .title(lang.tr("app-name"))
                .default_width(510)
                .default_height(420)
                .build()
        });
    window.set_widget_name("mass-incident");
    let actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
    actions.append(&diagnostics::button(lang));
    actions.append(&incident_details(lang, message));
    let stop = gtk::Button::with_label(&lang.tr("mass-close"));
    let application = app.downgrade();
    stop.connect_clicked(move |_| {
        if let Some(app) = application.upgrade() {
            app.quit()
        }
    });
    actions.append(&stop);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    let page = adw::StatusPage::builder()
        .icon_name("dialog-warning-symbolic")
        .title(lang.tr("status-paused"))
        .description(message.lines().next().unwrap_or_default())
        .child(&actions)
        .build();
    toolbar.set_content(Some(&page));
    window.set_content(Some(&toolbar));
    window.present();
}
fn show_error(window: &adw::ApplicationWindow, message: &str) {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_bottom_bar(&diagnostics::button(&Localizer::from_system()));
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(
        &adw::StatusPage::builder()
            .icon_name("dialog-error-symbolic")
            .description(message)
            .build(),
    ));
    window.set_content(Some(&toolbar));
    window.present();
}

#[cfg(test)]
mod tests {
    use gtk::gio;

    /// GtkApplication adds `<base path>/icons` to the icon theme, which looks
    /// for `<size>/apps/<name>.png` there: no theme folder in between.
    #[test]
    fn the_app_icon_is_where_the_icon_theme_looks() {
        gio::resources_register_include!("revolution-drive.gresource").unwrap();
        let icons = "/io/github/kasiol67/RevolutionDrive/icons";
        let path = format!("{icons}/256x256/apps/{}.png", super::APP_ID);
        assert!(gio::resources_lookup_data(&path, gio::ResourceLookupFlags::NONE).is_ok());
        // The real lookup needs a display (not in CI).
        if gtk::init().is_ok() {
            let theme = gtk::IconTheme::new();
            theme.set_search_path(&[] as &[&std::path::Path]);
            theme.add_resource_path(icons);
            assert!(theme.has_icon(super::APP_ID));
        }
    }
}

/// Each release is described in three places that must agree.
#[cfg(test)]
mod release_tests {
    const VERSION: &str = env!("CARGO_PKG_VERSION");

    fn read(path: &str) -> String {
        std::fs::read_to_string(format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn the_latest_release_notes_are_for_this_version() {
        let metainfo = read("data/io.github.kasiol67.RevolutionDrive.metainfo.xml");
        let latest = metainfo
            .split("<release version=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next());
        assert_eq!(latest, Some(VERSION), "newest <release> in the metainfo");

        let changelog = read("CHANGELOG.md");
        let current = format!("## [{VERSION}]");
        if !changelog.lines().any(|line| line.starts_with(&current)) {
            assert!(changelog.contains("## [Unreleased]"));
            assert!(metainfo.contains(&format!(
                "<release version=\"{VERSION}\" type=\"development\""
            )));
        }
    }
}

fn show_setup(window: &adw::ApplicationWindow, i18n: &Localizer, message: &str) {
    use revolution_drive_composition::recovery::{Session, Setup};
    let actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let entry = gtk::Entry::builder()
        .placeholder_text(i18n.tr("setup-folder"))
        .build();
    let close = gtk::Button::with_label(&i18n.tr("mass-close"));
    actions.append(&diagnostics::button(i18n));
    let retry = gtk::Button::with_label(&i18n.tr("setup-retry"));
    let preview = gtk::Button::with_label(&i18n.tr("reconstruct-start"));
    let results = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let weak = window.downgrade();
    close.connect_clicked(move |_| {
        if let Some(w) = weak.upgrade() {
            w.close()
        }
    });
    let weak = window.downgrade();
    let lang = i18n.clone();
    retry.connect_clicked(move |button| {
        button.set_sensitive(false);
        let weak = weak.clone();
        let lang = lang.clone();
        ctx::spawn(async move { Session::redetect(&lang) }, move |_| {
            if let Some(w) = weak.upgrade()
                && let Some(app) = w
                    .application()
                    .and_then(|a| a.downcast::<adw::Application>().ok())
            {
                w.close();
                activate(&app, false);
            }
        });
    });
    let lang = i18n.clone();
    let input = entry.clone();
    let list = results.clone();
    preview.connect_clicked(move |_| {
        while let Some(c) = list.first_child() {
            list.remove(&c);
        }
        let Ok(setup) = Setup::preview(input.text().as_str().into(), &lang) else {
            list.append(
                &gtk::Label::builder()
                    .label(lang.tr("setup-invalid"))
                    .wrap(true)
                    .build(),
            );
            return;
        };
        list.append(
            &gtk::Label::builder()
                .label(lang.tr("setup-summary"))
                .wrap(true)
                .build(),
        );
        let setup = std::sync::Arc::new(setup);
        if setup.has_pending() {
            let inspect = gtk::Button::with_label(&lang.tr("setup-inspect"));
            let details = gtk::Label::builder()
                .wrap(true)
                .selectable(true)
                .label(lang.tr("setup-protected"))
                .build();
            list.append(&inspect);
            list.append(&details);
            let held = setup.clone();
            let language = lang.clone();
            inspect.connect_clicked(move |button| {
                button.set_sensitive(false);
                let held = held.clone();
                let language = language.clone();
                let details = details.downgrade();
                crate::ctx::spawn(
                    async move { held.inspect_pending(&language).await },
                    move |result| {
                        if let Some(label) = details.upgrade() {
                            label.set_text(
                                &result.map(|rows| rows.join("\n")).unwrap_or_else(|e| e),
                            );
                        }
                    },
                );
            });
        }
        let choices = setup
            .bindings()
            .into_iter()
            .map(|s| {
                let row = gtk::CheckButton::new();
                row.set_child(Some(&gtk::Label::builder().label(s).wrap(true).build()));
                list.append(&row);
                row
            })
            .collect::<Vec<_>>();
        let apply = gtk::Button::with_label(&lang.tr("setup-apply"));
        let once = std::cell::RefCell::new(Some(setup));
        let result = gtk::Label::new(None);
        result.set_wrap(true);
        list.append(&apply);
        list.append(&result);
        let lang = lang.clone();
        apply.connect_clicked(move |b| {
            if !choices.iter().all(|c| c.is_active()) {
                result.set_text(&lang.tr("setup-summary"));
                return;
            }
            let Some(setup) = once.take() else { return };
            b.set_sensitive(false);
            let worker = lang.clone();
            let lang = lang.clone();
            let result = result.clone();
            ctx::spawn(async move { setup.confirm(&worker) }, move |r| {
                result.set_text(&r.err().unwrap_or_else(|| lang.tr("setup-done")))
            });
        });
    });
    let clear = results.clone();
    entry.connect_changed(move |_| {
        while let Some(c) = clear.first_child() {
            clear.remove(&c)
        }
    });
    actions.append(&close);
    actions.append(&retry);
    actions.append(&entry);
    actions.append(&preview);
    actions.append(&results);
    let page = adw::StatusPage::builder()
        .title(i18n.tr("reconstruct-start"))
        .description(glib::markup_escape_text(message))
        .child(&actions)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    window.set_content(Some(&toolbar));
    window.set_default_widget(Some(&close));
    window.present();
    close.grab_focus();
}

#[derive(Clone)]
struct FinalSummary {
    panel: gtk::ScrolledWindow,
    text: gtk::TextBuffer,
    ack: gtk::Button,
}
impl FinalSummary {
    fn new(lang: &Localizer) -> Self {
        let view = gtk::TextView::builder()
            .editable(false)
            .wrap_mode(gtk::WrapMode::WordChar)
            .build();
        let panel = gtk::ScrolledWindow::builder()
            .child(&view)
            .min_content_height(120)
            .build();
        let ack = gtk::Button::with_label(&lang.tr("diag-ack"));
        ack.set_sensitive(false);
        Self {
            panel,
            text: view.buffer(),
            ack,
        }
    }
    fn display(&self, content: &str) {
        self.text.set_text(content);
        self.ack.set_sensitive(!content.is_empty());
    }
    fn update(&self, current: &revolution_drive_composition::recovery::Session, lang: &Localizer) {
        if current.unresolved() != 0 {
            return self.display("");
        }
        let decisions = current.decisions(lang).join("\n");
        self.display(&format!("{}\n{decisions}", current.details(lang)));
    }
}

fn choice_name(c: Choice) -> &'static str {
    match c {
        Choice::Later => "review-later",
        Choice::Drive => "review-drive",
        Choice::Local => "review-local",
        Choice::Both => "review-both",
    }
}

struct PreviewItem {
    title: String,
    applicable: bool,
    queued: bool,
    copy: Option<std::path::PathBuf>,
}

fn preview_button(
    lang: &Localizer,
    choice: Choice,
    preview: &gtk::Label,
    confirm: &gtk::Button,
    inspect: impl Fn() -> Option<Vec<PreviewItem>> + 'static,
) -> gtk::Button {
    let button = gtk::Button::with_label(&lang.tr(choice_name(choice)));
    let lang = lang.clone();
    let preview = preview.clone();
    let confirm = confirm.clone();
    button.connect_clicked(move |_| {
        confirm.set_sensitive(false);
        let Some(items) = inspect() else {
            preview.set_text(&lang.tr("analysis-incomplete"));
            return;
        };
        let apply = items.iter().filter(|item| item.applicable).count();
        if apply == 0 {
            preview.set_text(&lang.tr("diag-skipped"));
            return;
        }
        let mut text = lang.tr_args(
            "review-preview",
            [
                ("apply", apply.to_string().into()),
                ("skip", (items.len() - apply).to_string().into()),
            ],
        );
        for item in items {
            let key = if item.applicable {
                choice_name(choice)
            } else {
                "diag-skipped"
            };
            text.push_str(&format!("\n{} · {}", lang.tr(key), item.title));
            if item.applicable {
                text.push('\n');
                text.push_str(&lang.tr(choice_effect(choice, item.queued)));
                if choice == Choice::Both
                    && let Some(path) = item.copy
                {
                    text.push_str(&format!(" {path:?}"));
                }
            }
        }
        preview.set_text(&text);
        confirm.set_sensitive(true);
    });
    button
}

type ReviewRow = (usize, gtk::CheckButton, gtk::Label, gtk::ListBoxRow, String);
type PendingGroup = std::rc::Rc<std::cell::RefCell<Option<(Choice, Vec<usize>)>>>;

fn show_matches(
    rows: &[ReviewRow],
    facets: &[(u32, u32, bool)],
    account: u32,
    category: u32,
    query: &str,
) {
    for (i, check, _, row, title) in rows {
        let (owner, kind, queued) = facets[*i];
        let visible = title.contains(query)
            && (account == 0 || account == owner)
            && (category == 0 || category == kind || (queued && category == 4));
        row.set_visible(visible);
        if !visible {
            check.set_active(false)
        }
    }
}

fn select_visible(rows: &[ReviewRow], active: bool) {
    for (_, c, _, r, _) in rows {
        c.set_active(r.is_visible() && c.is_sensitive() && active)
    }
}

fn invalidate_preview(
    rows: &[ReviewRow],
    confirm: &gtk::Button,
    preview: &gtk::Label,
) -> PendingGroup {
    let pending = PendingGroup::default();
    for (_, check, _, _, _) in rows {
        let confirm = confirm.clone();
        let pending = pending.clone();
        let clear = preview.clone();
        check.connect_toggled(move |_| {
            clear.set_text("");
            confirm.set_sensitive(false);
            pending.take();
        });
    }
    pending
}

fn review_rows(
    actions: &gtk::Box,
    lang: &Localizer,
    session: &std::rc::Rc<
        std::cell::RefCell<Option<revolution_drive_composition::recovery::Session>>,
    >,
    accept: &gtk::Button,
    final_report: &FinalSummary,
) {
    let summary = gtk::Label::new(None);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some(&lang.tr("review-search")));
    search.update_property(&[gtk::accessible::Property::Label(&lang.tr("review-search"))]);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    let mut facets = Vec::new();
    let mut owners = vec![lang.tr("review-accounts")];
    let mut rows = Vec::new();
    let labels = [Choice::Later, Choice::Drive, Choice::Local, Choice::Both];
    let stats = |review: &revolution_drive_composition::recovery::Session| {
        lang.tr_args(
            "review-count",
            [("count", review.unresolved().to_string().into())],
        )
    };
    {
        let session = session.borrow();
        let Some(review) = session.as_ref() else {
            return;
        };
        summary.set_text(&stats(review));
        actions.append(&summary);
        if review.rows().is_empty() {
            return;
        }
        for (i, d) in review.rows().iter().enumerate() {
            let account = owners
                .iter()
                .skip(1)
                .position(|a| a == &d.account)
                .map(|p| p + 1)
                .unwrap_or_else(|| {
                    owners.push(d.account.clone());
                    owners.len() - 1
                });
            let category = match (d.detail.local.is_some(), d.detail.remote.is_some()) {
                (true, true) => 1,
                (true, false) => 2,
                (false, true) => 3,
                (false, false) => 4,
            };
            facets.push((account as u32, category, d.has_queued_update()));
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let selected = gtk::CheckButton::new();
            let title = revolution_drive_composition::recovery::Session::description(d, lang);
            let text = gtk::Label::builder()
                .label(&title)
                .xalign(0.0)
                .wrap(true)
                .hexpand(true)
                .selectable(true)
                .build();
            selected.update_property(&[gtk::accessible::Property::Label(&title)]);
            selected.set_sensitive(d.detail.eligible);
            let status = gtk::Label::new(Some(&lang.tr(if d.detail.eligible {
                choice_name(d.choice)
            } else {
                d.reason.unwrap_or("analysis-incomplete")
            })));
            status.set_wrap(true);
            line.append(&selected);
            line.append(&text);
            line.append(&status);
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&line));
            list.append(&row);
            rows.push((i, selected, status, row, title.to_lowercase()));
        }
    }
    let rows = std::rc::Rc::new(rows);
    let filter = rows.clone();
    let owners =
        gtk::DropDown::from_strings(&owners.iter().map(String::as_str).collect::<Vec<_>>());
    let types = [
        "review-types",
        "review-competing",
        "review-local-only",
        "review-drive-only",
        "review-pending",
    ]
    .map(|k| lang.tr(k));
    let types = gtk::DropDown::from_strings(&types.iter().map(String::as_str).collect::<Vec<_>>());
    let fields = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    owners.update_property(&[gtk::accessible::Property::Label(
        &lang.tr("review-accounts"),
    )]);
    types.update_property(&[gtk::accessible::Property::Label(&lang.tr("review-types"))]);
    fields.append(&owners);
    fields.append(&types);
    let account = owners.downgrade();
    let category = types.downgrade();
    let query = search.downgrade();
    let refresh = std::rc::Rc::new(move || {
        let (Some(a), Some(t), Some(q)) = (account.upgrade(), category.upgrade(), query.upgrade())
        else {
            return;
        };
        let query = q.text().to_lowercase();
        show_matches(&filter, &facets, a.selected(), t.selected(), &query);
    });
    let update = refresh.clone();
    owners.connect_selected_notify(move |_| update());
    let update = refresh.clone();
    types.connect_selected_notify(move |_| update());
    search.connect_search_changed(move |_| refresh());
    actions.append(&fields);
    let tools = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let select = gtk::CheckButton::with_label(&lang.tr("review-select"));
    let all = rows.clone();
    select.connect_toggled(move |b| select_visible(&all, b.is_active()));
    tools.append(&select);
    let sort = gtk::Button::with_label("↑↓");
    sort.set_tooltip_text(Some(&lang.tr("review-sort")));
    sort.update_property(&[gtk::accessible::Property::Label(&lang.tr("review-sort"))]);
    let reverse = Cell::new(false);
    let sorted = list.clone();
    let order = rows.clone();
    sort.connect_clicked(move |_| {
        let desc = !reverse.get();
        reverse.set(desc);
        for (_, _, _, row, _) in order.iter() {
            sorted.remove(row)
        }
        for i in 0..order.len() {
            sorted.append(&order[if desc { order.len() - 1 - i } else { i }].3)
        }
    });
    tools.append(&sort);
    let preview = gtk::Label::new(None);
    preview.set_wrap(true);
    let confirm = gtk::Button::with_label(&lang.tr("review-save"));
    confirm.set_sensitive(false);
    let pending = invalidate_preview(&rows, &confirm, &preview);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    for choice in labels {
        let session = session.clone();
        let title_lang = lang.clone();
        let rows = rows.clone();
        let pending = pending.clone();
        let accept = accept.downgrade();
        let final_report = final_report.clone();
        let summary = summary.clone();
        let b = preview_button(lang, choice, &preview, &confirm, move || {
            let mut state = session.borrow_mut();
            pending.take();
            let review = state.as_mut()?;
            if let Some(accept) = accept.upgrade() {
                accept.set_sensitive(false)
            }
            let ids: Vec<_> = rows
                .iter()
                .filter(|(_, c, _, row, _)| c.is_active() && c.is_sensitive() && row.is_visible())
                .map(|r| r.0)
                .collect();
            let eligible: Vec<_> = ids
                .iter()
                .copied()
                .filter(|&i| review.rows()[i].allows(choice))
                .collect();
            if eligible.is_empty() {
                return Some(Vec::new());
            }
            final_report.display("");
            if review.inspect(&eligible, choice) != eligible {
                return None;
            }
            for &i in &eligible {
                rows[i].2.set_text(&title_lang.tr("review-later"))
            }
            summary.set_text(&title_lang.tr_args(
                "review-count",
                [("count", review.unresolved().to_string().into())],
            ));
            pending.replace(Some((choice, eligible)));
            Some(
                ids.iter()
                    .map(|&i| {
                        let row = &review.rows()[i];
                        PreviewItem {
                            title: revolution_drive_composition::recovery::Session::description(
                                row,
                                &title_lang,
                            ),
                            applicable: row.allows(choice),
                            queued: row.has_queued_update(),
                            copy: row.detail.copy.clone(),
                        }
                    })
                    .collect(),
            )
        });
        buttons.append(&b);
    }
    let session = session.clone();
    let accept = accept.clone();
    let lang = lang.clone();
    let info = preview.clone();
    let final_report = final_report.clone();
    confirm.connect_clicked(move |b| {
        let Some((choice, ids)) = pending.take() else {
            return;
        };
        let mut state = session.borrow_mut();
        let Some(review) = state.as_mut() else { return };
        b.set_sensitive(false);
        if !ids.iter().all(|&i| {
            rows[i].1.is_active()
                && rows[i].1.is_sensitive()
                && rows[i].3.is_visible()
                && review.rows()[i].allows(choice)
        }) || !matches!(review.decide(&ids,choice),Ok(n) if n==ids.len())
        {
            for &i in &ids {
                rows[i].2.set_text(&lang.tr("analysis-incomplete"))
            }
            summary.set_text(&lang.tr_args(
                "review-count",
                [("count", review.unresolved().to_string().into())],
            ));
            accept.set_sensitive(false);
            info.set_text(&lang.tr("analysis-incomplete"));
            return;
        }
        for i in ids {
            rows[i].2.set_text(&lang.tr(choice_name(choice)));
            rows[i].1.set_active(false)
        }
        summary.set_text(&lang.tr_args(
            "review-count",
            [("count", review.unresolved().to_string().into())],
        ));
        accept.set_sensitive(review.ready());
        final_report.update(review, &lang);
        info.set_text("");
    });
    actions.append(&search);
    actions.append(&tools);
    actions.append(
        &gtk::ScrolledWindow::builder()
            .min_content_height(190)
            .child(&list)
            .build(),
    );
    actions.append(&buttons);
    actions.append(
        &gtk::ScrolledWindow::builder()
            .propagate_natural_height(true)
            .max_content_height(110)
            .child(&preview)
            .build(),
    );
    actions.append(&confirm);
}

#[test]
fn b07_hidden_rows_invalidate_keyboard_selection() {
    if std::env::var_os("RD_REVIEW_GUI").is_none() {
        let child = std::process::Command::new("dbus-run-session")
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "b07_hidden_rows_invalidate_keyboard_selection",
                "--nocapture",
            ])
            .env("RD_REVIEW_GUI", "1")
            .output()
            .unwrap();
        assert!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    adw::init().unwrap();
    let facets = [(1, 1, true), (1, 1, false), (2, 1, false)];
    for tag in ["en-US", "pl", "es", "pt-BR"] {
        let lang = Localizer::new(tag);
        let rows: Vec<ReviewRow> = ["one", "held", "two"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| {
                let check = gtk::CheckButton::with_label(name);
                check.set_sensitive(i != 1);
                let row = gtk::ListBoxRow::new();
                row.set_child(Some(&check));
                (i, check, gtk::Label::new(None), row, name.into())
            })
            .collect();
        let confirm = gtk::Button::with_label(&lang.tr("review-save"));
        let preview = gtk::Label::new(None);
        let window = gtk::Window::new();
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        for (_, _, _, row, _) in &rows {
            list.append(row);
        }
        window.set_child(Some(&list));
        window.present();
        assert!(rows[0].1.grab_focus());
        assert!(list.child_focus(gtk::DirectionType::TabForward));
        assert!(rows[0].1.grab_focus());
        let pending = invalidate_preview(&rows, &confirm, &preview);
        assert!(rows[0].1.is_focusable());
        assert!(gtk::prelude::WidgetExt::activate(&rows[0].1));
        assert!(rows[0].1.is_active());
        select_visible(&rows, true);
        assert!(rows[2].1.is_active() && !rows[1].1.is_active());
        pending.replace(Some((Choice::Both, vec![0, 2])));
        preview.set_text(&lang.tr(choice_effect(Choice::Both, true)));
        confirm.set_sensitive(true);
        show_matches(&rows, &facets, 1, 4, "");
        assert!(!rows[2].1.is_active() && !rows[2].3.is_visible());
        assert!(rows[0].1.is_active());
        assert!(pending.borrow().is_none() && preview.text().is_empty() && !confirm.is_sensitive());
        show_matches(&rows, &facets, 0, 0, "two");
        assert!(!rows[0].1.is_active() && !rows[2].1.is_active());
        select_visible(&rows, true);
        assert!(rows[2].1.is_active() && !rows[0].1.is_active());
        window.close();
    }
}

#[test]
fn mass_details_wrap_without_an_approval_action() {
    if std::env::var_os("RD_MASS_DETAILS_GUI").is_none() {
        let child = std::process::Command::new("dbus-run-session")
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mass_details_wrap_without_an_approval_action",
                "--nocapture",
            ])
            .env("RD_MASS_DETAILS_GUI", "1")
            .output()
            .unwrap();
        assert!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    adw::init().unwrap();
    let app = adw::Application::builder()
        .application_id(crate::APP_ID)
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    for tag in ["en-US", "pl", "es", "pt-BR"] {
        let lang = Localizer::new(tag);
        let message = format!(
            "{}\n{}",
            lang.tr("mass-notification"),
            lang.tr("mass-unavailable")
        );
        let details = incident_details(&lang, &message);
        assert!(!details.is_expanded());
        details.set_expanded(true);
        assert_eq!(
            details.label().as_deref(),
            Some(lang.tr("mass-details").as_str())
        );
        let label = details.child().unwrap().downcast::<gtk::Label>().unwrap();
        assert!(label.wraps() && !label.uses_markup());
        assert_eq!(label.text().as_str(), message);
        show_incident(&app, &lang, &message);
        show_incident(&app, &lang, &lang.tr("mass-unavailable"));
        assert_eq!(app.windows().len(), 1);
        let window = app.windows().remove(0);
        assert!(window.is_visible());
        window.close();
        assert!(app.windows().is_empty());
        show_incident(&app, &lang, &message);
        assert_eq!(app.windows().len(), 1);
        app.windows().remove(0).close();
    }
}
