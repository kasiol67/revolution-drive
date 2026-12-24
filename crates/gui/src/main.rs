//! `revolution-drive-gui`: GTK4 + libadwaita interface, living in the system tray
//! while it keeps accounts in sync.
//!
//! GTK runs on the main thread; use cases and background sync run on a Tokio
//! runtime (see [`ctx::runtime`]) and their results come back to the main thread.

mod account_page;
mod accounts_page;
mod autostart;
mod ctx;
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
use revolution_drive_composition::host::{Notice, StartError, SyncHost};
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
    // Only the first activation may start hidden; later ones (launching the
    // app again, clicking the tray icon) show the window.
    let first = Cell::new(true);
    app.connect_activate(move |app| activate(app, first.replace(false) && hidden));
    // GApplication would reject our own flag.
    app.run_with_args::<&str>(&[])
}

fn activate(app: &adw::Application, hidden: bool) {
    if let Some(window) = app.windows().into_iter().next() {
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
            return show_review(&window, &i18n, &message, None);
        }
        Err(message) => return show_error(&window, &message),
    };
    // Notices come from the sync thread; notifications are sent from GTK's.
    let (notices_tx, mut notices) = tokio::sync::mpsc::unbounded_channel::<Notice>();
    let notify = Box::new(move |notice: Notice| {
        let _ = notices_tx.send(notice);
    });
    let host = ctx::runtime().block_on(SyncHost::start(
        services.clone(),
        i18n.clone(),
        Box::new(|_| {}),
        notify,
    ));
    let (app_ref, notifying) = (app.downgrade(), services.clone());
    glib::spawn_future_local(async move {
        while let Some(notice) = notices.recv().await {
            let enabled = notifying
                .local
                .get_settings()
                .execute()
                .is_ok_and(|s| s.notifications);
            if let (true, Some(app)) = (enabled, app_ref.upgrade()) {
                notifications::send(&app, &notice);
            }
        }
    });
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
        Ok(host) => tray::start(i18n, host),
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
        window.present();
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
        if !shown.as_ref().is_some_and(tray::Shown::get)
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
                        Ok(mut review) => {
                            show_review(&window, &view, &review.details(&view), Some(review))
                        }
                        Err(error) => show_review(&window, &view, &error, None),
                    }
                }
            },
        );
    });
    actions.append(&run);
    if let Some(review) = session.filter(|review| review.ready()) {
        let accept = gtk::Button::with_label(&i18n.tr("recovery-approve"));
        let once = std::cell::RefCell::new(Some(review));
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
                            Ok(()) => {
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

fn show_error(window: &adw::ApplicationWindow, message: &str) {
    let toolbar = adw::ToolbarView::new();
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
