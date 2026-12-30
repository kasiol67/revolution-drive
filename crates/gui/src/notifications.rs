//! Desktop notifications (freedesktop.org, through GNotification).

use adw::prelude::*;
use gtk::{gio, glib};
use revolution_drive_composition::{
    LocalServices, Services,
    problems::{self, Category, Request, Snapshot},
};
use revolution_drive_i18n::{FluentValue, Localizer};
use std::sync::Arc;
use tokio::sync::watch;

pub const CATEGORY_COUNT: usize = Category::Mass as usize + 1;
pub type Badge = (Option<Category>, [usize; CATEGORY_COUNT]);
pub fn register(app: &adw::Application) {
    let open = gio::SimpleAction::new("open-problem", Some(glib::VariantTy::STRING));
    let weak = app.downgrade();
    open.connect_activate(move |_, v| {
        if let (Some(app), Some(token)) = (weak.upgrade(), v.and_then(|v| v.str())) {
            show(&app, Some(token));
        }
    });
    app.add_action(&open);
    let list = gio::SimpleAction::new("problems", None);
    let weak = app.downgrade();
    list.connect_activate(move |_, _| {
        if let Some(app) = weak.upgrade() {
            show(&app, None)
        }
    });
    app.add_action(&list);
}

fn body(i18n: &Localizer, category: Category, count: usize) -> String {
    let total = i18n.tr_args(
        "notify-attention-title",
        [("count", FluentValue::from(count))],
    );
    format!("{} · {total}", i18n.tr(problems::title(category)))
}

pub fn monitor(
    app: &adw::Application,
    services: Arc<Services>,
    i18n: Localizer,
) -> watch::Receiver<Badge> {
    let weak = app.downgrade();
    let (tx, rx) = watch::channel((None, [0; CATEGORY_COUNT]));
    // One snapshot after a burst. Ignore Activity while the host is still
    // publishing a batch. Neither a reminder nor a click sends a command.
    let mut previous = None;
    let mut alerted: Option<String> = None;
    glib::spawn_future_local(async move {
        loop {
            glib::timeout_future_seconds(2).await;
            if weak.upgrade().is_none() {
                break;
            }
            let worker = services.clone();
            let lang = i18n.clone();
            let Ok(Some((badge, enabled, alert))) = crate::ctx::runtime()
                .spawn_blocking(move || {
                    let enabled = worker
                        .local
                        .get_settings()
                        .execute()
                        .is_ok_and(|s| s.notifications);
                    let alert = worker.local.state.mass_notice().map(|n| {
                        let message = LocalServices::format_incident(&lang, &n);
                        (n.key, message)
                    });
                    let Ok(current) = worker.local.problem_snapshot(Request::Inspect) else {
                        let alert = alert?;
                        let mut count = [0; CATEGORY_COUNT];
                        count[Category::Mass as usize] = 1;
                        return Some(((Some(Category::Mass), count), enabled, Some(alert)));
                    };
                    let mut count = [0; CATEGORY_COUNT];
                    for issue in &current.view.issues {
                        count[issue.category as usize] += 1;
                    }
                    let badge = (
                        current
                            .view
                            .issues
                            .first()
                            .map(|i| i.category)
                            .filter(|k| *k != Category::Pending),
                        count,
                    );
                    Some((badge, enabled, alert))
                })
                .await
            else {
                continue;
            };
            let Some(app) = weak.upgrade() else { break };
            if let Some((key, message)) = alert
                && alerted.as_ref() != Some(&key)
            {
                crate::show_incident(&app, &i18n, &message);
                alerted = Some(key);
            }
            tx.send_if_modified(|old| {
                if *old == badge {
                    false
                } else {
                    *old = badge;
                    true
                }
            });
            if previous.replace(badge) != Some(badge) && enabled {
                continue;
            }
            let worker = services.clone();
            if let Ok(Ok(current)) = crate::ctx::runtime()
                .spawn_blocking(move || worker.local.problem_snapshot(Request::Poll(enabled)))
                .await
            {
                for id in &current.view.withdraw {
                    app.withdraw_notification(id)
                }
                for (id, token, category, count) in current.view.notices {
                    let notification = gio::Notification::new(&i18n.tr("app-name"));
                    notification.set_body(Some(&body(&i18n, category, count)));
                    notification.set_priority(gio::NotificationPriority::Normal);
                    notification.set_icon(&gio::ThemedIcon::new(crate::APP_ID));
                    notification.set_default_action_and_target_value(
                        "app.open-problem",
                        Some(&token.to_variant()),
                    );
                    app.send_notification(Some(&id), &notification);
                }
            }
        }
    });
    rx
}

/// Also available when ordinary service startup is blocked.
pub fn startup_incident(app: &adw::Application, i18n: &Localizer) {
    if let Some(token) = LocalServices::incident_notification(i18n) {
        let notification = gio::Notification::new(&i18n.tr("app-name"));
        notification.set_body(Some(&i18n.tr("mass-held")));
        notification.set_priority(gio::NotificationPriority::Normal);
        notification
            .set_default_action_and_target_value("app.open-problem", Some(&token.to_variant()));
        app.send_notification(Some("incident"), &notification);
    }
}

fn show(app: &adw::Application, target: Option<&str>) {
    let i18n = Localizer::from_system();
    let window = app
        .windows()
        .into_iter()
        .find(|w| w.widget_name() == "problem-view")
        .and_then(|w| w.downcast::<adw::ApplicationWindow>().ok())
        .unwrap_or_else(|| {
            let w = adw::ApplicationWindow::builder()
                .application(app)
                .title(i18n.tr("problems-title"))
                .default_width(580)
                .default_height(540)
                .build();
            w.set_widget_name("problem-view");
            w
        });
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.pack_end(&crate::diagnostics::button(&i18n));
    toolbar.add_top_bar(&header);
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.set_margin_top(18);
    page.set_margin_bottom(18);
    page.set_margin_start(18);
    page.set_margin_end(18);
    let scroller = gtk::ScrolledWindow::builder()
        .child(&page)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    toolbar.set_content(Some(&scroller));
    if target.is_some() {
        let all = gtk::Button::with_label(&i18n.tr("problems-title"));
        all.set_action_name(Some("app.problems"));
        header.pack_start(&all);
    }
    window.set_content(Some(&toolbar));
    window.present();
    if let Some(id) = target.and_then(LocalServices::open_maintenance) {
        app.withdraw_notification(&id);
        page.append(&label(&i18n.tr("diag-protection-held")));
        gtk::gio::prelude::ActionGroupExt::activate_action(app, "protection", None);
        return;
    }
    if let Some(warning) = LocalServices::incident_warning(&i18n, target) {
        page.append(&label(&warning));
        return;
    }
    let spinner = gtk::Spinner::new();
    page.append(&spinner);
    spinner.start();
    let (weak, content, app) = (window.downgrade(), toolbar.downgrade(), app.downgrade());
    let token = target.map(str::to_owned);
    let request = token.clone();
    let language = i18n.clone();
    crate::ctx::spawn(
        async move {
            let local = LocalServices::new(&language)?;
            let checked = local
                .authorize_problems(request.as_deref(), &language)
                .await?;
            Ok::<_, String>((local, checked))
        },
        move |result| {
            let (Some(window), Some(toolbar), Some(app)) =
                (weak.upgrade(), content.upgrade(), app.upgrade())
            else {
                return;
            };
            if !window.is_visible()
                || window.content().as_ref() != Some(toolbar.upcast_ref::<gtk::Widget>())
            {
                return;
            }
            page.remove(&spinner);
            let result = result.and_then(|(local, checked)| {
                let snapshot = local
                    .acknowledge(token.as_deref(), &checked)
                    .map_err(|_| i18n.tr("problem-stale"))?;
                for id in &snapshot.view.withdraw {
                    app.withdraw_notification(id)
                }
                Ok((Arc::new(local), Arc::new(snapshot)))
            });
            match result {
                Ok((local, snapshot)) => {
                    if token.is_some()
                        && snapshot.view.issues.iter().any(|issue| issue.protection())
                    {
                        gtk::gio::prelude::ActionGroupExt::activate_action(
                            &app,
                            "protection",
                            None,
                        );
                    }
                    if snapshot.view.issues.is_empty() {
                        page.append(&label(&i18n.tr("problem-empty")))
                    }
                    let eligible: Vec<_> = snapshot
                        .view
                        .issues
                        .iter()
                        .filter(|i| i.upload.as_ref().is_some_and(|s| s.terminal))
                        .cloned()
                        .collect();
                    if eligible.len() > 1 {
                        page.append(&retry(local.clone(), snapshot.clone(), eligible, &i18n));
                    }
                    for issue in &snapshot.view.issues {
                        let row = gtk::Box::new(gtk::Orientation::Vertical, 6);
                        row.set_margin_top(6);
                        let info = label(&local.describe_issue(&snapshot, issue, &i18n));
                        info.set_selectable(true);
                        row.append(&info);
                        if let Some(upload) = &issue.upload {
                            let technical = gtk::Expander::new(Some(&i18n.tr("problem-technical")));
                            let reason = match upload.reason.as_str() {
                                "pending" | "unconfirmed" | "in-flight" | "permission"
                                | "legacy" | "manual" | "preflight" | "rejected" => {
                                    upload.reason.as_str()
                                }
                                _ => "unknown",
                            };
                            let code = format!(
                                "RD/{:?}/{} · {}+{}",
                                issue.category, reason, upload.writes, upload.probes
                            );
                            let details = gtk::Box::new(gtk::Orientation::Vertical, 5);
                            details.append(&label(&code));
                            let copy = gtk::Button::with_label(&i18n.tr("problem-copy"));
                            copy.connect_clicked(move |b| b.clipboard().set_text(&code));
                            details.append(&copy);
                            technical.set_child(Some(&details));
                            row.append(&technical);
                            if upload.terminal {
                                row.append(&retry(
                                    local.clone(),
                                    snapshot.clone(),
                                    vec![issue.clone()],
                                    &i18n,
                                ));
                            } else {
                                row.append(&label(&i18n.tr("problem-wait")))
                            }
                        }
                        if issue.allocation() {
                            row.append(&retry(
                                local.clone(),
                                snapshot.clone(),
                                vec![issue.clone()],
                                &i18n,
                            ));
                        }
                        if local.problem_path(&snapshot, issue).is_some() {
                            let locate = gtk::Button::with_label(&i18n.tr("gui-open-folder"));
                            let (l, s, i, w) = (
                                local.clone(),
                                snapshot.clone(),
                                issue.clone(),
                                window.downgrade(),
                            );
                            locate.connect_clicked(move |_| {
                                if let Some(path) = l.problem_path(&s, &i)
                                    && let Some(parent) = path.parent()
                                {
                                    gtk::FileLauncher::new(Some(&gio::File::for_path(parent)))
                                        .launch(
                                            w.upgrade().as_ref(),
                                            gio::Cancellable::NONE,
                                            |_| {},
                                        );
                                }
                            });
                            row.append(&locate);
                        }
                        page.append(&row);
                        page.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
                    }
                    let weak = window.downgrade();
                    let valid = snapshot.valid.clone();
                    let content = toolbar.downgrade();
                    glib::timeout_add_seconds_local(1, move || {
                        if content.upgrade().is_none() {
                            return glib::ControlFlow::Break;
                        }
                        if !valid() {
                            if let Some(w) = weak.upgrade() {
                                w.close()
                            }
                            return glib::ControlFlow::Break;
                        }
                        glib::ControlFlow::Continue
                    });
                }
                Err(message) => page.append(&label(&message)),
            }
        },
    );
}

fn label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .build()
}

// Even a single checked retry can read the entire source and perform
// a due SQLite backup. Keep the validation and publication on one worker.
async fn retry_worker(work: impl FnOnce() -> bool + Send + 'static) -> bool {
    tokio::task::spawn_blocking(work).await.unwrap_or(false)
}

fn retry(
    local: Arc<LocalServices>,
    snapshot: Arc<Snapshot>,
    issues: Vec<problems::Issue>,
    i18n: &Localizer,
) -> gtk::Button {
    let button = gtk::Button::with_label(&i18n.tr(if issues.len() > 1 {
        "problem-retry-all"
    } else {
        "problem-retry"
    }));
    let i18n = i18n.clone();
    button.connect_clicked(move |b| {
        b.set_sensitive(false);
        let weak = b.downgrade();
        let (worker, checked, batch, lang) = (
            local.clone(),
            snapshot.clone(),
            issues.clone(),
            i18n.clone(),
        );
        let labels = i18n.clone();
        crate::ctx::spawn(
            retry_worker(move || {
                let mut queued = 0;
                for issue in &batch {
                    if worker.request_retry(&checked, issue, &lang).is_ok() {
                        queued += 1
                    }
                }
                queued == batch.len()
            }),
            move |ok| {
                if let Some(b) = weak.upgrade() {
                    b.set_label(&labels.tr(if ok {
                        "problem-queued"
                    } else {
                        "problem-stale"
                    }));
                }
            },
        );
    });
    button
}

/// Closing the window without a tray icon to bring it back: says that sync
/// goes on, and how to get back or stop it.
pub fn send_still_running(app: &adw::Application, i18n: &Localizer) {
    let notification = gio::Notification::new(&i18n.tr("notify-background-title"));
    notification.set_body(Some(&i18n.tr("notify-background-body")));
    notification.set_default_action("app.show-window");
    app.send_notification(Some("background"), &notification);
}

#[test]
fn desktop_text_contains_only_localized_counts_and_categories() {
    for tag in ["pl", "en-US", "es", "pt-BR"] {
        let i18n = Localizer::new(tag);
        for n in [1, 2, 3, 5, 200] {
            let deletions = body(&i18n, Category::Deletions, n);
            assert!(deletions.contains(&i18n.tr("problem-deletions")));
            assert!(!deletions.contains(&i18n.tr("mass-held")));
            assert!(body(&i18n, Category::Mass, n).contains(&i18n.tr("mass-held")));
            let alert = body(&i18n, Category::Schedule, n);
            assert!(alert.contains(&i18n.tr("problem-schedule")));
            assert!(!alert.contains(['@', '/', '\\']));
            let text = body(&i18n, Category::Transfer, n);
            assert!(text.contains(&i18n.tr("problem-failed")));
            assert!(!text.contains(['@', '/', '\\']));
            assert_ne!(text, body(&i18n, Category::Unconfirmed, n));
            if n == 200 {
                assert!(text.contains("200"))
            }
        }
    }
}

#[test]
fn rp07_retry_keeps_the_main_context_responsive_until_publication_finishes() {
    use std::{sync::mpsc, time::Duration};
    let context = glib::MainContext::new();
    let (release, wait) = mpsc::channel();
    let (started, ready) = tokio::sync::oneshot::channel();
    let work = crate::ctx::runtime().spawn(retry_worker(move || {
        started.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(10)).is_ok()
    }));
    context.block_on(async move {
        ready.await.unwrap();
        glib::timeout_future(Duration::from_millis(1)).await;
        assert!(!work.is_finished());
        release.send(()).unwrap();
        assert!(work.await.unwrap());
    });
}
