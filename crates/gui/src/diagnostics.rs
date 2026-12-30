//! Shared, non-modal diagnostics, including before profile startup succeeds.
use adw::prelude::*;
use revolution_drive_composition::diagnostics::{self as service, Span, View};
use revolution_drive_i18n::Localizer;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

const PAGES: [&str; 6] = [
    "diag-status",
    "diag-activity",
    "diag-databases",
    "diag-backups",
    "diag-journal",
    "diag-report",
];

fn copy_notices(trial: bool, incomplete_backup: bool) -> impl Iterator<Item = &'static str> {
    [
        trial.then_some("diag-interrupted-trial"),
        incomplete_backup.then_some("diag-incomplete-copy"),
    ]
    .into_iter()
    .flatten()
}

fn text(value: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(value)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .xalign(0.0)
        .build()
}
fn button_for(l: &Localizer, key: &str) -> gtk::Button {
    let b = gtk::Button::with_label(&l.tr(key));
    b.set_halign(gtk::Align::Start);
    b
}
pub fn button(l: &Localizer) -> gtk::Button {
    let b = button_for(l, "diag-title");
    b.set_action_name(Some("app.diagnostics"));
    b
}
pub fn register(app: &adw::Application) {
    for (name, page) in [("diagnostics", 0), ("protection", 3)] {
        let action = gtk::gio::SimpleAction::new(name, None);
        let weak = app.downgrade();
        action.connect_activate(move |_, _| {
            if let Some(app) = weak.upgrade() {
                show(&app, page)
            }
        });
        app.add_action(&action);
    }
}
fn show(app: &adw::Application, page: u32) {
    if let Some(window) = app
        .windows()
        .into_iter()
        .find(|w| w.widget_name() == "diagnostics")
    {
        if page == 3 {
            let _ =
                gtk::prelude::WidgetExt::activate_action(&window, "win.select-protection", None);
        }
        window.present();
        return;
    }
    let l = Localizer::from_system();
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(l.tr("diag-title"))
        .default_width(670)
        .default_height(610)
        .build();
    window.set_widget_name("diagnostics");
    let bar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let refresh = button_for(&l, "diag-check");
    header.pack_end(&refresh);
    bar.add_top_bar(&header);
    let container = gtk::Box::new(gtk::Orientation::Vertical, 12);
    container.set_margin_top(12);
    container.set_margin_start(20);
    container.set_margin_end(20);
    container.set_margin_bottom(16);
    let names = PAGES.map(|k| l.tr(k));
    let pages = gtk::DropDown::from_strings(&names.each_ref().map(String::as_str));
    pages.set_widget_name("sections");
    let select = gtk::gio::SimpleAction::new("select-protection", None);
    let picker = pages.downgrade();
    select.connect_activate(move |_, _| {
        if let Some(picker) = picker.upgrade() {
            picker.set_selected(3);
            picker.grab_focus();
        }
    });
    window.add_action(&select);
    pages.set_selected(page);
    pages.update_property(&[gtk::accessible::Property::Label(&l.tr("diag-title"))]);
    container.append(&pages);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&content)
        .build();
    container.append(&scroll);
    bar.set_content(Some(&container));
    window.set_content(Some(&bar));
    let state = Rc::new(RefCell::new(None::<Arc<View>>));
    let owner = window.downgrade();
    let data = state.clone();
    let lang = l.clone();
    let body = content.downgrade();
    pages.connect_selected_notify(move |p| {
        if let (Some(w), Some(body), Some(view)) =
            (owner.upgrade(), body.upgrade(), data.borrow().clone())
        {
            render(&w, &body, &lang, p.selected(), view)
        }
    });
    let owner = window.downgrade();
    let combo = pages.downgrade();
    let body = content.downgrade();
    let tasks = Rc::new(RefCell::new(None::<tokio::task::AbortHandle>));
    let current = tasks.clone();
    window.connect_close_request(move |_| {
        if let Some(task) = current.take() {
            task.abort()
        }
        gtk::glib::Propagation::Proceed
    });
    refresh.connect_clicked(move |b| {
        let Some(body) = body.upgrade() else { return };
        b.set_sensitive(false);
        state.take();
        clear(&body);
        body.append(&text(&l.tr("gui-quota-loading")));
        let (owner, body, combo, data, lang, check) = (
            owner.clone(),
            body.downgrade(),
            combo.clone(),
            state.clone(),
            l.clone(),
            b.downgrade(),
        );
        tasks.replace(Some(crate::ctx::spawn(
            async { service::inspect() },
            move |v| {
                if let (Some(w), Some(body), Some(combo), Some(check)) = (
                    owner.upgrade(),
                    body.upgrade(),
                    combo.upgrade(),
                    check.upgrade(),
                ) {
                    let view = Arc::new(v);
                    data.replace(Some(view.clone()));
                    render(&w, &body, &lang, combo.selected(), view);
                    check.set_sensitive(true);
                }
            },
        )));
    });
    window.present();
    pages.grab_focus();
    refresh.emit_clicked();
}
fn clear(body: &gtk::Box) {
    while let Some(child) = body.first_child() {
        body.remove(&child)
    }
}
fn render(w: &adw::ApplicationWindow, body: &gtk::Box, l: &Localizer, n: u32, v: Arc<View>) {
    clear(body);
    let Some(key) = PAGES.get(n as usize) else {
        return;
    };
    body.set_widget_name(key);
    let title = text(&l.tr(key));
    title.add_css_class("title-2");
    body.append(&title);
    body.append(&text(&format!(
        "{} · {}",
        l.tr("diag-checked"),
        service::date(l, v.checked)
    )));
    if v.db.is_none() {
        body.append(&text(&l.tr("diag-limited")))
    }
    match n {
        0 => {
            body.append(&text(&v.state(l)));
            let problems = button_for(l, "problems-title");
            problems.set_action_name(Some("app.problems"));
            body.append(&problems);
            if v.db.as_ref().is_some_and(|db| db.recovery) {
                let review = button_for(l, "analysis-run");
                let owner = w.downgrade();
                review.connect_clicked(move |_| {
                    if let Some(win) = owner.upgrade()
                        && let Some(app) = win.application()
                    {
                        win.close();
                        app.activate();
                    }
                });
                body.append(&review);
            }
        }
        1 | 4 => {
            if let Some(j) = &v.journal {
                body.append(&text(&l.tr_args(
                    "diag-interval",
                    [
                        ("start", j.first.to_string().into()),
                        ("end", j.position.to_string().into()),
                        ("size", j.bytes.to_string().into()),
                    ],
                )));
                body.append(&text(&format!(
                    "{} · {}",
                    l.tr("diag-active"),
                    l.bytes(j.active_bytes)
                )));
                body.append(&text(&format!(
                    "{} · {}",
                    l.tr("diag-audit"),
                    if j.last_audit == 0 {
                        l.tr("diag-unavailable")
                    } else {
                        service::date(l, j.last_audit)
                    }
                )));
                let expander = gtk::Expander::new(Some(&l.tr("diag-technical")));
                expander.set_child(Some(&text(&format!(
                    "technical_generation = {}\nsync_generation = {}",
                    j.technical_generation, j.sync_generation
                ))));
                body.append(&expander);
                if n == 1
                    && v.db
                        .as_ref()
                        .is_some_and(|db| db.state.is_some() && !db.recovery)
                {
                    let reveal = button_for(l, "diag-reveal");
                    let owner = w.downgrade();
                    let weak = body.downgrade();
                    let lang = l.clone();
                    reveal.connect_clicked(move |b| {
                        b.set_sensitive(false);
                        let (owner, weak, lang) = (owner.clone(), weak.clone(), lang.clone());
                        crate::ctx::spawn(
                            async {
                                let mut data = service::inspect();
                                let ok = data.reveal().await;
                                (data, ok)
                            },
                            move |(v, ok)| {
                                if let (Some(w), Some(body)) = (owner.upgrade(), weak.upgrade())
                                    && body.widget_name() == "diag-activity"
                                {
                                    if ok {
                                        render(&w, &body, &lang, 1, Arc::new(v))
                                    } else {
                                        body.append(&text(&lang.tr("gui-keyring-body")))
                                    }
                                }
                            },
                        );
                    });
                    body.append(&reveal);
                }
                if j.partial {
                    body.append(&text(&l.tr("diag-partial")));
                }
                history(body, l, &v);
            } else if let Some((start, end)) = v.db.as_ref().and_then(|db| db.interval) {
                body.append(&text(&l.tr_args(
                    "diag-gap",
                    [
                        ("start", start.to_string().into()),
                        ("end", end.to_string().into()),
                    ],
                )));
            } else {
                body.append(&text(&l.tr("review-generation")))
            }
        }
        2 => {
            for (name, size) in [
                ("diag-state", v.db.as_ref().and_then(|d| d.state)),
                ("diag-index", v.db.as_ref().and_then(|d| d.index)),
                ("diag-versions", None),
            ] {
                body.append(&text(&format!(
                    "{} · {}",
                    l.tr(name),
                    size.map_or_else(
                        || l.tr("diag-unavailable"),
                        |s| format!("{} · {s} B", l.tr("diag-verified"))
                    )
                )));
            }
            body.append(&text(&v.state(l)));
        }
        3 => {
            let Some(db) = v.db.as_ref() else { return };
            let feedback = text("");
            body.append(&text(&l.tr("diag-automatic")));
            let verified = |value| {
                l.tr(match value {
                    Some(true) => "diag-verified",
                    Some(false) => "diag-broken-chain",
                    None => "diag-unavailable",
                })
            };
            for (key, value) in [
                ("diag-active", db.active_valid),
                ("diag-archive-chain", db.archive_valid),
            ] {
                body.append(&text(&format!("{} · {}", l.tr(key), verified(value))));
            }
            if db.maintenance {
                body.append(&text(&l.tr("diag-protection-held")));
            }
            if let Some(usage) = &db.protection {
                for (key, n) in [
                    ("diag-snapshot-size", usage.backups),
                    ("diag-journal", usage.journal),
                    ("diag-allocated", usage.allocated),
                    ("diag-incident-files", usage.incidents),
                    ("diag-incident-allocated", usage.incident_allocated),
                    ("diag-wal", usage.wal),
                ] {
                    body.append(&text(&format!("{} · {}", l.tr(key), l.bytes(n))));
                }
                for (key, value) in [
                    ("diag-reserved-here", usage.reserved.map(|r| r.0)),
                    ("diag-reserved-volume", usage.reserved.map(|r| r.1)),
                ] {
                    let amount = value
                        .map(|n| l.bytes(n))
                        .unwrap_or_else(|| l.tr("diag-unavailable"));
                    body.append(&text(&format!("{} · {}", l.tr(key), amount)));
                }
                if usage.shortfall > 0 {
                    body.append(&text(&format!(
                        "{} · {}",
                        l.tr("diag-space-shortfall"),
                        l.bytes(usage.shortfall)
                    )));
                }
                for key in copy_notices(usage.interrupted_trial, usage.incomplete_backup) {
                    body.append(&text(&l.tr(key)));
                }
                if usage.retention_waiting {
                    body.append(&text(&l.tr("diag-retention-waiting")));
                }
                if usage.abnormal {
                    body.append(&text(&l.tr("diag-growth")));
                }
                if usage.pinned {
                    body.append(&text(&l.tr("diag-pinned")));
                }
            } else {
                body.append(&text(&l.tr("diag-unavailable")));
            }
            if db.recovery {
                let rescan = button_for(l, "diag-rescan");
                let (lang, note) = (l.clone(), feedback.downgrade());
                rescan.connect_clicked(move |b| {
                    b.set_sensitive(false);
                    let (worker, lang, note) = (lang.clone(), lang.clone(), note.clone());
                    crate::ctx::spawn(
                        async move {
                            revolution_drive_composition::recovery::Session::redetect(&worker)
                                .is_ok()
                        },
                        move |ok| {
                            if let Some(label) = note.upgrade() {
                                label.set_text(&lang.tr(if ok {
                                    "diag-done"
                                } else {
                                    "analysis-incomplete"
                                }))
                            }
                        },
                    );
                });
                body.append(&rescan);
            }
            body.append(&feedback);
            body.append(&text(&l.tr_args(
                "diag-copies",
                [
                    ("valid", db.backups.len().into()),
                    ("bad", db.rejected.into()),
                ],
            )));
            for copy in &db.backups {
                let b = button_for(l, "diag-restore");
                let info = format!(
                    "{} · {} · {} B · #{}",
                    service::date(l, copy.utc),
                    l.tr(if copy.class == "manual" {
                        "diag-class-manual"
                    } else {
                        match copy.class {
                            "technical" => "diag-point",
                            "hourly" => "diag-hourly",
                            "daily" => "diag-daily",
                            "pre-migration" => "diag-pre-migration",
                            "pre-repair" => "diag-before-repair",
                            "epoch" => "diag-epoch",
                            _ => "diag-pre-recovery",
                        }
                    }),
                    copy.size,
                    copy.generation
                );
                let info = format!(
                    "{} · {} · {}",
                    info,
                    l.tr("diag-copy-chain"),
                    verified(copy.continuous)
                );
                body.append(&text(&info));
                let (id, lang, note, owner) = (
                    copy.id.clone(),
                    l.clone(),
                    feedback.downgrade(),
                    w.downgrade(),
                );
                b.connect_clicked(move |_| {
                    let Some(owner) = owner.upgrade() else { return };
                    let dialog = adw::AlertDialog::builder()
                        .heading(lang.tr("diag-restore"))
                        .body(format!("{}\n{info}", lang.tr("diag-restore-body")))
                        .build();
                    dialog.add_response("cancel", &lang.tr("gui-cancel"));
                    dialog.add_response("select", &lang.tr("diag-restore"));
                    dialog.set_default_response(Some("cancel"));
                    dialog.set_close_response("cancel");
                    let (id, lang, note) = (id.clone(), lang.clone(), note.clone());
                    dialog.connect_response(Some("select"), move |_, _| {
                        let (id, lang, note) = (id.clone(), lang.clone(), note.clone());
                        crate::ctx::spawn(async move { service::select(&id) }, move |ok| {
                            if let Some(label) = note.upgrade() {
                                label.set_text(&lang.tr(if ok {
                                    "diag-reopen"
                                } else {
                                    "diag-failed"
                                }))
                            }
                        });
                    });
                    dialog.present(Some(&owner));
                });
                body.append(&b);
            }
        }
        5 => export(w, body, l, v),
        _ => {}
    }
}
fn entry(l: &Localizer, key: &str) -> gtk::Entry {
    let input = gtk::Entry::builder().placeholder_text(l.tr(key)).build();
    input.update_property(&[gtk::accessible::Property::Label(&l.tr(key))]);
    input
}
fn history(body: &gtk::Box, l: &Localizer, v: &View) {
    let rows = v.lines(l);
    let fields = [
        "diag-search",
        "review-accounts",
        "diag-date",
        "diag-action",
        "diag-result",
    ]
    .map(|key| entry(l, key));
    let output = text("");
    let next = button_for(l, "diag-next");
    let prev = button_for(l, "diag-prev");
    let page = Rc::new(Cell::new(0usize));
    let position = page.clone();
    let filter = fields.each_ref().map(|f| f.downgrade());
    let label = output.downgrade();
    let (a, b) = (prev.downgrade(), next.downgrade());
    let empty = l.tr("diag-empty");
    let lang = l.clone();
    let redraw = Rc::new(move || {
        let (Some(output), Some(prev), Some(next)) = (label.upgrade(), a.upgrade(), b.upgrade())
        else {
            return;
        };
        let q = filter.each_ref().map(|e| {
            e.upgrade()
                .map(|f| f.text().to_lowercase())
                .unwrap_or_default()
        });
        let shown = rows
            .iter()
            .filter(|(time, account, action, result, line)| {
                line.to_lowercase().contains(&q[0])
                    && account.to_lowercase().contains(&q[1])
                    && (q[2].is_empty()
                        || service::date(&lang, *time).to_lowercase().contains(&q[2]))
                    && action.to_lowercase().contains(&q[3])
                    && result.to_lowercase().contains(&q[4])
            })
            .skip(position.get() * 50)
            .take(51)
            .collect::<Vec<_>>();
        prev.set_sensitive(position.get() > 0);
        next.set_sensitive(shown.len() > 50);
        let lines = shown
            .iter()
            .take(50)
            .map(|r| r.4.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        output.set_text(if lines.is_empty() { &empty } else { &lines });
    });
    for field in &fields {
        let (page, draw) = (page.clone(), redraw.clone());
        field.connect_changed(move |_| {
            page.set(0);
            draw()
        });
        body.append(field)
    }
    let nav = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    for (forward, b) in [(false, prev), (true, next)] {
        let (page, draw) = (page.clone(), redraw.clone());
        b.connect_clicked(move |_| {
            page.set(if forward {
                page.get() + 1
            } else {
                page.get().saturating_sub(1)
            });
            draw()
        });
        nav.append(&b);
    }
    body.append(&nav);
    body.append(&output);
    redraw();
}
fn export(w: &adw::ApplicationWindow, body: &gtk::Box, l: &Localizer, v: Arc<View>) {
    body.append(&text(&l.tr("diag-private")));
    let names = ["diag-hour", "diag-day", "diag-week", "diag-custom"].map(|k| l.tr(k));
    let range = gtk::DropDown::from_strings(&names.each_ref().map(String::as_str));
    range.set_selected(1);
    range.update_property(&[gtk::accessible::Property::Label(&l.tr("diag-report"))]);
    let from = entry(l, "diag-from");
    let until = entry(l, "diag-until");
    body.append(&range);
    body.append(&from);
    body.append(&until);
    let preview = button_for(l, "diag-preview");
    let output = text("");
    let save = button_for(l, "diag-save");
    save.set_sensitive(false);
    let current = Rc::new(RefCell::new(None::<Arc<service::Preview>>));
    let cached = current.clone();
    let submit = save.downgrade();
    let label = output.downgrade();
    let invalidate = Rc::new(move || {
        cached.take();
        if let (Some(save), Some(label)) = (submit.upgrade(), label.upgrade()) {
            save.set_sensitive(false);
            label.set_text("")
        }
    });
    for input in [&from, &until] {
        input.set_visible(false);
        let invalid = invalidate.clone();
        input.connect_changed(move |_| invalid());
    }
    let (start, end) = (from.downgrade(), until.downgrade());
    range.connect_selected_notify(move |r| {
        invalidate();
        for field in [&start, &end] {
            if let Some(entry) = field.upgrade() {
                entry.set_visible(r.selected() == 3)
            }
        }
    });
    let (lang, submit, cached, label) = (
        l.clone(),
        save.downgrade(),
        current.clone(),
        output.downgrade(),
    );
    preview.connect_clicked(move |_| {
        let (Some(save), Some(label)) = (submit.upgrade(), label.upgrade()) else {
            return;
        };
        let span = if range.selected() == 3 {
            Span::custom(&from.text(), &until.text())
        } else {
            Span::last(range.selected(), v.checked)
        };
        let report = span.and_then(|s| v.preview(&lang, s)).map(Arc::new);
        save.set_sensitive(report.is_some());
        label.set_text(
            &report
                .as_ref()
                .map_or_else(|| lang.tr("diag-failed"), |r| r.text()),
        );
        cached.replace(report);
    });
    let feedback = text("");
    let (lang, parent, note) = (l.clone(), w.downgrade(), feedback.downgrade());
    save.connect_clicked(move |_| {
        let (Some(owner), Some(report)) = (parent.upgrade(), current.borrow().clone()) else {
            return;
        };
        let dialog = gtk::FileDialog::builder()
            .title(lang.tr("diag-save"))
            .initial_name("diagnostics.zip")
            .build();
        let (cached, lang, note) = (current.clone(), lang.clone(), note.clone());
        gtk::glib::spawn_future_local(async move {
            let Ok(file) = dialog.save_future(Some(&owner)).await else {
                return;
            };
            let Some(label) = note.upgrade() else { return };
            let Some(dst) = file.path() else {
                label.set_text(&lang.tr("diag-failed"));
                return;
            };
            if !cached
                .borrow()
                .as_ref()
                .is_some_and(|shown| Arc::ptr_eq(&report, shown))
            {
                return;
            }
            let worker = lang.clone();
            crate::ctx::spawn(async move { report.save(&worker, &dst) }, move |ok| {
                label.set_text(&lang.tr(if ok { "diag-saved" } else { "diag-failed" }))
            });
        });
    });
    body.append(&preview);
    body.append(
        &gtk::ScrolledWindow::builder()
            .min_content_height(220)
            .child(&output)
            .build(),
    );
    body.append(&save);
    body.append(&feedback);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    fn find(w: &gtk::Widget, pred: &impl Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
        if pred(w) {
            return Some(w.clone());
        }
        let mut current = w.first_child();
        while let Some(child) = current {
            if let Some(found) = find(&child, pred) {
                return Some(found);
            }
            current = child.next_sibling();
        }
        None
    }
    #[test]
    fn rp06_trial_files_do_not_imply_a_missing_backup() {
        assert_eq!(copy_notices(false, false).count(), 0);
        for tag in ["en-US", "pl", "es", "pt-BR"] {
            let l = Localizer::new(tag);
            let alerts = |trial, backup| {
                copy_notices(trial, backup)
                    .map(|key| l.tr(key))
                    .collect::<Vec<_>>()
            };
            let trial = l.tr("diag-interrupted-trial");
            let missing = l.tr("diag-incomplete-copy");
            assert_ne!(trial, missing);
            assert_eq!(alerts(true, false), std::slice::from_ref(&trial));
            assert_eq!(alerts(false, true), std::slice::from_ref(&missing));
            assert_eq!(alerts(true, true), [trial, missing]);
        }
    }

    #[test]
    fn r4_queued_choice_preview() {
        use crate::{Choice, PreviewItem, preview_button};
        if std::env::var_os("RD_GUI_QUEUE_TEST").is_none() {
            let child = Command::new("dbus-run-session")
                .arg("--")
                .arg(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "diagnostics::tests::r4_queued_choice_preview",
                    "--nocapture",
                ])
                .env("RD_GUI_QUEUE_TEST", "1")
                .output()
                .unwrap();
            assert!(
                child.status.success()
                    && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
                "GTK queue preview failed: {}",
                String::from_utf8_lossy(&child.stderr)
            );
            return;
        }
        adw::init().unwrap();
        for tag in ["en-US", "pl", "es", "pt-BR"] {
            let lang = Localizer::new(tag);
            let preview = gtk::Label::new(None);
            let save = gtk::Button::with_label(&lang.tr("review-save"));
            save.set_sensitive(false);
            let summary = crate::FinalSummary::new(&lang);
            let failed = preview_button(&lang, Choice::Local, &preview, &save, || None);
            for (choice, key, plain) in [
                (Choice::Local, "review-queued-local", "review-local-body"),
                (Choice::Drive, "review-queued-drive", "review-drive-body"),
                (Choice::Both, "review-queued-both", "review-both-body"),
                (Choice::Later, "review-queued-later", "recovery-keep"),
            ] {
                let button = preview_button(&lang, choice, &preview, &save, || {
                    Some(vec![
                        PreviewItem {
                            title: "edit <A>".into(),
                            applicable: true,
                            queued: true,
                            copy: Some("edit.copy".into()),
                        },
                        PreviewItem {
                            title: "other".into(),
                            applicable: true,
                            queued: false,
                            copy: Some("other.copy".into()),
                        },
                        PreviewItem {
                            title: "held".into(),
                            applicable: false,
                            queued: true,
                            copy: Some("held.copy".into()),
                        },
                    ])
                });
                assert!(!save.is_sensitive());
                button.emit_clicked();
                let text = preview.text();
                assert!(text.contains("edit <A>") && text.contains(&lang.tr("diag-skipped")));
                assert_eq!(text.matches(lang.tr(key).as_str()).count(), 1);
                assert!(text.contains(&lang.tr(plain)));
                assert_eq!(text.contains("edit.copy"), choice == Choice::Both);
                assert!(!text.contains("held.copy"));
                assert!(save.is_sensitive() && !summary.ack.is_sensitive());
                failed.emit_clicked();
                assert!(!save.is_sensitive());
                assert_eq!(preview.text(), lang.tr("analysis-incomplete"));
            }
        }
    }

    #[test]
    fn u4_actions_sections_and_preview_in_limited_startup() {
        if std::env::var_os("RD_GUI_DIAGNOSTICS_TEST").is_none() {
            for locale in ["en_US", "pl_PL", "es_ES", "pt_BR"] {
                let status = Command::new("dbus-run-session")
                    .arg("--")
                    .arg(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "diagnostics::tests::u4_actions_sections_and_preview_in_limited_startup",
                        "--nocapture",
                    ])
                    .env("RD_GUI_DIAGNOSTICS_TEST", locale)
                    .env("LANGUAGE", locale)
                    .env("LANG", locale)
                    .env("LC_MESSAGES", locale)
                    .env("LC_ALL", locale)
                    .output()
                    .unwrap();
                assert!(
                    status.status.success()
                        && String::from_utf8_lossy(&status.stdout).contains("1 passed"),
                    "isolated GTK action failed: {}",
                    String::from_utf8_lossy(&status.stderr)
                );
            }
            return;
        }
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("io.github.kasiol67.RevolutionDrive.Test")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        register(&app);
        gtk::gio::prelude::ActionGroupExt::activate_action(&app, "diagnostics", None);
        let window = app.windows().pop().unwrap();
        assert!(window.is_visible() && window.default_widget().is_none());
        let root = window.upcast_ref::<gtk::Widget>();
        let lookup = |key: &str| find(root, &|w| w.widget_name() == key);
        let wait = |key: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while lookup(key).is_none() {
                assert!(std::time::Instant::now() < deadline, "missing {key}");
                gtk::glib::MainContext::default().iteration(false);
            }
        };
        wait("diag-status");
        let pages = lookup("sections")
            .unwrap()
            .downcast::<gtk::DropDown>()
            .unwrap();
        assert!(pages.is_focusable() || pages.first_child().is_some());
        assert!(pages.grab_focus());
        assert!(root.child_focus(gtk::DirectionType::TabForward));
        assert!(root.child_focus(gtk::DirectionType::TabBackward));
        for _ in 0..2 {
            gtk::gio::prelude::ActionGroupExt::activate_action(&app, "protection", None);
            wait("diag-backups");
            assert_eq!(pages.selected(), 3);
            assert_eq!(app.windows().len(), 1);
            assert!(!window.is_modal());
        }
        for (index, key) in PAGES.iter().enumerate() {
            pages.set_selected(index as u32);
            wait(key);
            assert!(lookup(key).unwrap().is_visible());
        }
        let lang = Localizer::from_system();
        let expected = Localizer::new(&std::env::var("RD_GUI_DIAGNOSTICS_TEST").unwrap());
        assert_eq!(lang.language(), expected.language());
        let synthetic = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let mut sample = View::default();
        sample.journal = Some(Default::default());
        let owner = window.downcast_ref::<adw::ApplicationWindow>().unwrap();
        render(owner, &synthetic, &lang, 1, Arc::new(sample));
        let details = find(synthetic.upcast_ref(), &|w| w.is::<gtk::Expander>())
            .unwrap()
            .downcast::<gtk::Expander>()
            .unwrap();
        assert!(!details.is_expanded());
        assert_eq!(
            details.label().as_deref(),
            Some(lang.tr("diag-technical").as_str())
        );
        details.set_expanded(true);
        assert!(details.is_expanded());
        let button = |key: &str| {
            find(root, &|w| {
                w.downcast_ref::<gtk::Button>()
                    .is_some_and(|b| b.label().as_deref() == Some(lang.tr(key).as_str()))
            })
            .unwrap()
            .downcast::<gtk::Button>()
            .unwrap()
        };
        let summary = crate::FinalSummary::new(&lang);
        assert!(!summary.ack.is_sensitive());
        let viewed = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = viewed.clone();
        let text = summary.text.clone();
        summary.ack.connect_clicked(move |_| {
            assert_eq!(
                text.text(&text.start_iter(), &text.end_iter(), false),
                "Current report"
            );
            flag.set(true);
        });
        summary.display("Current report");
        assert!(summary.ack.is_sensitive() && !viewed.get());
        summary.ack.emit_clicked();
        assert!(viewed.get());
        summary.display("");
        assert!(!summary.ack.is_sensitive());
        let save = button("diag-save");
        assert!(!save.is_sensitive());
        let preview = button("diag-preview");
        assert!(preview.grab_focus());
        preview.emit_clicked();
        assert!(save.is_sensitive());
        let label = find(root, &|w| {
            w.downcast_ref::<gtk::Label>()
                .is_some_and(|s| s.text().starts_with("summary.txt"))
        })
        .unwrap()
        .downcast::<gtk::Label>()
        .unwrap();
        assert!(label.text().contains("diagnostics.json"));
        assert!(!label.text().contains("access_token"));
        assert!(!label.text().contains(&std::env::var("HOME").unwrap()));
        assert!(save.grab_focus());
        let range = find(&lookup("diag-report").unwrap(), &|w| {
            w.is::<gtk::DropDown>()
        })
        .unwrap()
        .downcast::<gtk::DropDown>()
        .unwrap();
        range.set_selected(3);
        assert!(label.text().is_empty());
        assert!(!save.is_sensitive());
        button("diag-preview").emit_clicked();
        assert!(!save.is_sensitive());
        window.close();
    }
}
