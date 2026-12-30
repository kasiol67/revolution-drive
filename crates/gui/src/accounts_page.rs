use std::cell::RefCell;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::gio;
use revolution_drive_application::ports::{AccountRepository, PendingAuthorization};
use revolution_drive_composition::{ClientConfig, PendingSignIn};
use revolution_drive_domain::Account;

use crate::ctx::{Ctx, keep_alive, navigation_page, spawn};
use crate::{account_page, preferences};

enum LinkOutcome {
    Linked(String),
    CommittedWarning(revolution_drive_application::AppError),
    Unlock,
    Failed(revolution_drive_application::AppError),
}

impl LinkOutcome {
    fn from_commit(
        result: Result<
            revolution_drive_application::use_cases::AddedAccount,
            revolution_drive_application::AppError,
        >,
    ) -> Self {
        use revolution_drive_application::AppError;
        match result {
            Ok(added) => Self::Linked(added.info.account.email.to_string()),
            Err(AppError::Credentials(e)) if e.is_committed() => {
                Self::CommittedWarning(AppError::Credentials(e))
            }
            Err(AppError::Credentials(e)) if e.is_locked() => Self::Unlock,
            Err(e) => Self::Failed(e),
        }
    }

    fn changed(&self) -> bool {
        matches!(self, Self::Linked(_) | Self::CommittedWarning(_))
    }
}

#[test]
fn active_grant_warns_and_refreshes_instead_of_prompting_for_unlock() {
    use revolution_drive_application::{AppError, ports::PortError};
    let outcome = LinkOutcome::from_commit(Err(AppError::Credentials(PortError::durability())));
    assert!(outcome.changed());
    let LinkOutcome::CommittedWarning(e) = outcome else {
        panic!("expected committed warning")
    };
    for tag in ["en-US", "pl", "es", "pt-BR"] {
        let t = revolution_drive_i18n::Localizer::new(tag);
        assert_eq!(t.app_error(&e), t.tr("error-vault-durability"));
        assert_ne!(t.app_error(&e), t.tr("gui-keyring-body"));
    }
    let locked = LinkOutcome::from_commit(Err(AppError::Credentials(PortError::locked())));
    assert!(!locked.changed());
    assert!(matches!(locked, LinkOutcome::Unlock));
    let unavailable = LinkOutcome::from_commit(Err(AppError::Credentials(PortError::isolation())));
    assert!(matches!(unavailable, LinkOutcome::Failed(_)));
}

/// Lists linked accounts with their storage usage, and lets the user link and
/// unlink accounts.
struct AccountsPage {
    ctx: Rc<Ctx>,
    /// Shows either `list` or `status`.
    stack: gtk::Stack,
    list: adw::PreferencesPage,
    /// Rebuilt on every refresh.
    group: RefCell<adw::PreferencesGroup>,
    status: adw::StatusPage,
}

pub fn build(ctx: &Rc<Ctx>) -> adw::NavigationPage {
    let i18n = &ctx.i18n;
    let list = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::new();
    list.add(&group);
    let status = adw::StatusPage::new();
    let stack = gtk::Stack::new();
    stack.add_child(&list);
    stack.add_child(&status);

    let header = adw::HeaderBar::new();
    let add = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(i18n.tr("gui-add-account"))
        .build();
    header.pack_start(&add);
    let problems = gtk::Button::builder()
        .icon_name("dialog-warning-symbolic")
        .tooltip_text(i18n.tr("problems-title"))
        .action_name("app.problems")
        .build();
    header.pack_end(&problems);
    let local = ctx.services.clone();
    let weak = problems.downgrade();
    let language = i18n.clone();
    gtk::glib::timeout_add_seconds_local(2, move || {
        let Some(button) = weak.upgrade() else {
            return gtk::glib::ControlFlow::Break;
        };
        if let Ok(current) = local
            .local
            .problem_snapshot(revolution_drive_composition::problems::Request::Inspect)
        {
            let count = current
                .view
                .issues
                .iter()
                .filter(|i| i.category != revolution_drive_composition::problems::Category::Pending)
                .count();
            if count > 0 {
                button.add_css_class("warning")
            } else {
                button.remove_css_class("warning")
            }
            button.set_tooltip_text(Some(&format!(
                "{} ({count})",
                language.tr("problems-title")
            )));
        }
        gtk::glib::ControlFlow::Continue
    });
    let menu = gio::Menu::new();
    menu.append(
        Some(&i18n.tr("gui-preferences")),
        Some("accounts.preferences"),
    );
    menu.append(Some(&i18n.tr("gui-about")), Some("accounts.about"));
    let quit = gio::Menu::new();
    quit.append(Some(&i18n.tr("gui-quit")), Some("app.quit"));
    menu.append_section(None, &quit);
    header.pack_end(
        &gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text(i18n.tr("gui-main-menu"))
            .menu_model(&menu)
            .build(),
    );

    let root = navigation_page(&i18n.tr("app-name"), &header, &stack);
    let page = Rc::new(AccountsPage {
        ctx: ctx.clone(),
        stack,
        list,
        group: RefCell::new(group),
        status,
    });

    let actions = gio::SimpleActionGroup::new();
    let preferences = gio::SimpleAction::new("preferences", None);
    let weak = Rc::downgrade(&page);
    preferences.connect_activate(move |_, _| {
        if let Some(page) = weak.upgrade() {
            preferences::present(&page.ctx);
        }
    });
    actions.add_action(&preferences);
    let about = gio::SimpleAction::new("about", None);
    let weak = Rc::downgrade(&page);
    about.connect_activate(move |_, _| {
        if let Some(page) = weak.upgrade() {
            present_about(&page.ctx);
        }
    });
    actions.add_action(&about);
    root.insert_action_group("accounts", Some(&actions));

    let weak = Rc::downgrade(&page);
    add.connect_clicked(move |button| {
        if let Some(page) = weak.upgrade() {
            page.add_account(button);
        }
    });
    // Refresh when coming back from an account's page.
    let weak = Rc::downgrade(&page);
    root.connect_shown(move |_| {
        if let Some(page) = weak.upgrade() {
            page.refresh();
        }
    });
    page.refresh();
    keep_alive(&root, page);
    root
}

impl AccountsPage {
    fn refresh(self: &Rc<Self>) {
        let i18n = &self.ctx.i18n;
        match self.ctx.services.local.list_accounts().execute() {
            Err(e) => self.show_status(
                "dialog-error-symbolic",
                &i18n.tr("gui-load-error-title"),
                &i18n.app_error(&e),
            ),
            Ok(list) if list.is_empty() => self.show_status(
                crate::APP_ID,
                &i18n.tr("gui-oauth-setup-title"),
                &i18n.tr("gui-oauth-setup-body"),
            ),
            Ok(list) => {
                let group = adw::PreferencesGroup::builder()
                    .title(i18n.tr("gui-accounts-title"))
                    .build();
                for account in &list {
                    group.add(&self.account_row(account));
                }
                self.list.remove(&self.group.replace(group.clone()));
                self.list.add(&group);
                self.stack.set_visible_child(&self.list);
            }
        }
    }

    fn show_status(&self, icon: &str, title: &str, description: &str) {
        self.status.set_icon_name(Some(icon));
        self.status.set_title(title);
        self.status.set_description(Some(description));
        self.stack.set_visible_child(&self.status);
    }

    fn account_row(self: &Rc<Self>, account: &Account) -> adw::ActionRow {
        let i18n = &self.ctx.i18n;
        let row = adw::ActionRow::builder()
            .title(account.email.as_str())
            .subtitle(i18n.tr("gui-quota-loading"))
            // Emails and names are user data, not Pango markup.
            .use_markup(false)
            .activatable(true)
            .build();
        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(i18n.tr("gui-remove-account"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let weak = Rc::downgrade(self);
        let removed = account.clone();
        remove.connect_clicked(move |button| {
            if let Some(page) = weak.upgrade() {
                page.confirm_remove(button, &removed);
            }
        });
        row.add_suffix(&remove);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));

        let weak = Rc::downgrade(self);
        let opened = account.clone();
        row.connect_activated(move |_| {
            if let Some(page) = weak.upgrade() {
                page.ctx
                    .push(&account_page::build(&page.ctx, opened.clone()));
            }
        });
        self.load_quota(&row, account);
        row
    }

    fn load_quota(self: &Rc<Self>, row: &adw::ActionRow, account: &Account) {
        let services = self.ctx.services.clone();
        let account = account.clone();
        let (row, weak) = (row.downgrade(), Rc::downgrade(self));
        spawn(
            async move { services.account_status().execute(&account).await },
            move |result| {
                let (Some(row), Some(page)) = (row.upgrade(), weak.upgrade()) else {
                    return;
                };
                let i18n = &page.ctx.i18n;
                match result {
                    Ok(info) => {
                        let quota = i18n.quota(&info.quota);
                        row.set_subtitle(&match info.account.display_name {
                            Some(name) => format!("{name} · {quota}"),
                            None => quota,
                        });
                    }
                    Err(e) => {
                        row.set_subtitle(&i18n.tr("gui-quota-error"));
                        row.set_tooltip_text(Some(&i18n.app_error(&e)));
                    }
                }
            },
        );
    }

    fn add_account(self: &Rc<Self>, button: &gtk::Button) {
        button.set_sensitive(false);
        let services = self.ctx.services.clone();
        let (weak, button) = (Rc::downgrade(self), button.clone());
        spawn(
            async move { services.tokens.credentials().profiles().await },
            move |result| {
                button.set_sensitive(true);
                let Some(page) = weak.upgrade() else { return };
                match result {
                    Ok(names) => page.setup(&button, names),
                    Err(e) if e.is_locked() => page.retry(&button),
                    Err(e) => page.ctx.toast(
                        &page
                            .ctx
                            .i18n
                            .app_error(&revolution_drive_application::AppError::Credentials(e)),
                    ),
                }
            },
        );
    }

    fn retry(self: &Rc<Self>, button: &gtk::Button) {
        let t = &self.ctx.i18n;
        let dialog = adw::AlertDialog::new(
            Some(&t.tr("gui-keyring-title")),
            Some(&t.tr("gui-keyring-body")),
        );
        dialog.add_response("retry", &t.tr("gui-retry"));
        dialog.add_response("cancel", &t.tr("gui-cancel"));
        dialog.set_close_response("cancel");
        let (weak, button) = (Rc::downgrade(self), button.clone());
        dialog.connect_response(Some("retry"), move |_, _| {
            if let Some(page) = weak.upgrade() {
                page.add_account(&button);
            }
        });
        dialog.present(self.ctx.window().as_ref());
    }

    fn setup(self: &Rc<Self>, button: &gtk::Button, names: Vec<String>) {
        let t = &self.ctx.i18n;
        let dialog = adw::AlertDialog::new(
            Some(&t.tr("gui-oauth-setup-title")),
            Some(&t.tr("oauth-input-guidance")),
        );
        let list = gtk::ListBox::builder()
            .css_classes(["boxed-list"])
            .selection_mode(gtk::SelectionMode::None)
            .build();
        let profiles = adw::ComboRow::builder()
            .title(t.tr("gui-oauth-saved"))
            .build();
        if !names.is_empty() {
            let labels = gtk::StringList::new(&[]);
            for name in &names {
                labels.append(name);
            }
            profiles.set_model(Some(&labels));
            list.append(&profiles);
            dialog.add_response("saved", &t.tr("gui-oauth-saved"));
        }
        let id = adw::PasswordEntryRow::builder()
            .title(t.tr("gui-oauth-client-id"))
            .build();
        let secret = adw::PasswordEntryRow::builder()
            .title(t.tr("gui-oauth-client-secret"))
            .build();
        list.append(&id);
        list.append(&secret);
        dialog.set_extra_child(Some(&list));
        dialog.add_response("manual", &t.tr("gui-oauth-custom"));
        dialog.add_response("import", &t.tr("gui-oauth-import"));
        dialog.add_response("cancel", &t.tr("gui-cancel"));
        dialog.set_close_response("cancel");
        let (weak, button) = (Rc::downgrade(self), button.clone());
        dialog.connect_response(None, move |_, response| {
            let manual = (response == "manual")
                .then(|| ClientConfig::manual(id.text().to_string(), secret.text().to_string()));
            id.set_text("");
            secret.set_text("");
            let Some(page) = weak.upgrade() else { return };
            match response {
                "saved" => {
                    if let Some(name) = names.get(profiles.selected() as usize) {
                        page.authorize(&button, Ok(name.clone()));
                    }
                }
                "manual" => page.authorize(&button, Err(manual.flatten())),
                "import" => {
                    let (weak, button) = (weak.clone(), button.clone());
                    gtk::FileDialog::new().open(
                        page.ctx.window().as_ref(),
                        gio::Cancellable::NONE,
                        move |result| {
                            if let (Ok(file), Some(page)) = (result, weak.upgrade()) {
                                let Some(path) = file.path() else {
                                    page.authorize(&button, Err(None));
                                    return;
                                };
                                button.set_sensitive(false);
                                spawn(async move { ClientConfig::import(&path) }, move |config| {
                                    button.set_sensitive(true);
                                    if let Some(page) = weak.upgrade() {
                                        page.authorize(&button, Err(config));
                                    }
                                });
                            }
                        },
                    );
                }
                _ => {}
            }
        });
        dialog.present(self.ctx.window().as_ref());
    }

    fn authorize(
        self: &Rc<Self>,
        button: &gtk::Button,
        selection: Result<String, Option<ClientConfig>>,
    ) {
        if matches!(selection, Err(None)) {
            self.ctx.toast(&self.ctx.i18n.tr("error-oauth-input"));
            return;
        }
        button.set_sensitive(false);
        let services = self.ctx.services.clone();
        let (weak, button) = (Rc::downgrade(self), button.clone());
        spawn(
            async move {
                let profile = match selection {
                    Ok(name) => name,
                    Err(Some(config)) => {
                        services
                            .tokens
                            .credentials()
                            .add_profile(config.client_id, config.client_secret)
                            .await?
                    }
                    Err(None) => unreachable!(),
                };
                services
                    .add_account()
                    .start_with(services.tokens.auth().start_profile(profile))
                    .await
            },
            move |result| {
                let Some(page) = weak.upgrade() else { return };
                match result {
                    Ok(pending) => page.wait_for_sign_in(&button, pending),
                    Err(e) if e.is_committed() => {
                        button.set_sensitive(true);
                        page.ctx.toast(&page.ctx.i18n.tr("error-vault-durability"));
                    }
                    Err(e) => {
                        button.set_sensitive(true);
                        if e.is_locked() {
                            page.retry(&button);
                        } else {
                            page.ctx.toast(
                                &page
                                    .ctx
                                    .i18n
                                    .app_error(&revolution_drive_application::AppError::Auth(e)),
                            );
                        }
                    }
                }
            },
        );
    }

    fn wait_for_sign_in(
        self: &Rc<Self>,
        button: &gtk::Button,
        pending: revolution_drive_application::use_cases::PendingLink<PendingSignIn>,
    ) {
        let i18n = &self.ctx.i18n;
        let url = pending.url().to_owned();
        gtk::UriLauncher::new(&url).launch(
            self.ctx.window().as_ref(),
            gio::Cancellable::NONE,
            |_| {},
        );

        let dialog = adw::AlertDialog::new(
            Some(&i18n.tr("gui-add-waiting-title")),
            Some(&i18n.tr("gui-add-waiting-body")),
        );

        let reopen = gtk::Button::with_label(&i18n.tr("gui-open-browser"));
        let parent = self.ctx.window().map(|w| w.downgrade());
        reopen.connect_clicked(move |_| {
            let window = parent.as_ref().and_then(|w| w.upgrade());
            gtk::UriLauncher::new(&url).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
        });
        dialog.set_extra_child(Some(&reopen));
        dialog.add_response("cancel", &i18n.tr("gui-cancel"));
        dialog.set_close_response("cancel");

        let services = self.ctx.services.clone();
        let (finished, weak, add) = (dialog.downgrade(), Rc::downgrade(self), button.clone());

        // The main loop arbitrates cancellation even if a completed network
        // result is already queued for delivery. Only commit is non-cancellable.
        let cancelled = Rc::new(std::cell::Cell::new(false));
        let check = cancelled.clone();
        let abort = spawn(
            async move { services.add_account().verify(pending).await },
            move |result| {
                if check.get() {
                    return;
                }
                if let Some(dialog) = finished.upgrade() {
                    dialog.force_close();
                }
                let Some(page) = weak.upgrade() else { return };
                let verified = match result {
                    Ok(value) => value,
                    Err(e) => {
                        add.set_sensitive(true);
                        page.ctx.toast(&page.ctx.i18n.app_error(&e));
                        return;
                    }
                };
                let services = page.ctx.services.clone();
                spawn(
                    async move {
                        let result =
                            LinkOutcome::from_commit(services.add_account().commit(verified).await);
                        if result.changed() {
                            crate::ctx::wake_host().await;
                        }
                        result
                    },
                    move |result| {
                        add.set_sensitive(true);
                        let Some(page) = weak.upgrade() else { return };
                        let i18n = &page.ctx.i18n;
                        if result.changed() {
                            page.refresh();
                        }
                        match result {
                            LinkOutcome::Linked(email) => page
                                .ctx
                                .toast(&i18n.tr_args("account-added", [("email", email.into())])),
                            LinkOutcome::Unlock => page.retry(&add),
                            LinkOutcome::CommittedWarning(e) | LinkOutcome::Failed(e) => {
                                page.ctx.toast(&i18n.app_error(&e))
                            }
                        }
                    },
                );
            },
        );
        let add = button.downgrade();
        dialog.connect_response(Some("cancel"), move |_, _| {
            cancelled.set(true);
            abort.abort();
            if let Some(add) = add.upgrade() {
                add.set_sensitive(true);
            }
        });
        dialog.present(self.ctx.window().as_ref());
    }

    fn confirm_remove(self: &Rc<Self>, parent: &gtk::Button, account: &Account) {
        let i18n = &self.ctx.i18n;
        let Ok(revision) = self.ctx.services.local.accounts.revision() else {
            self.ctx.toast(&i18n.tr("error-isolation"));
            return;
        };
        let email = account.email.to_string();
        let dialog = adw::AlertDialog::new(
            Some(&i18n.tr_args("gui-remove-confirm-title", [("email", email.into())])),
            Some(&i18n.tr("gui-remove-confirm-body")),
        );
        dialog.add_responses(&[
            ("cancel", &i18n.tr("gui-cancel")),
            ("remove", &i18n.tr("gui-remove")),
        ]);
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        let weak: Weak<Self> = Rc::downgrade(self);
        let expected = account.clone();
        dialog.connect_response(Some("remove"), move |_, _| {
            let Some(page) = weak.upgrade() else { return };
            let services = page.ctx.services.clone();
            let expected = expected.clone();
            let revision = revision.clone();
            let weak = Rc::downgrade(&page);
            spawn(
                async move {
                    let result = services.remove_account().disconnect_confirmed(&expected,&revision).await;
                    if result.is_ok() || matches!(&result, Err(revolution_drive_application::AppError::Credentials(e)) if e.is_committed()) {
                        crate::ctx::wake_host().await;
                    }
                    result
                },
                move |result| {
                    let Some(page) = weak.upgrade() else { return };
                    let i18n = &page.ctx.i18n;
                    let message = match result {
                        Ok(removed) => i18n.tr_args(
                            "account-removed",
                            [("email", removed.email.to_string().into())],
                        ),
                        Err(e) => i18n.app_error(&e),
                    };
                    page.ctx.toast(&message);
                    page.refresh();
                },
            );
        });
        dialog.present(Some(parent));
    }
}

fn present_about(ctx: &Rc<Ctx>) {
    let i18n = &ctx.i18n;
    let repository = env!("CARGO_PKG_REPOSITORY");
    let about = adw::AboutDialog::builder()
        .application_name(i18n.tr("app-name"))
        .application_icon(crate::APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .comments(i18n.tr("gui-about-comments"))
        .website(repository)
        .issue_url(format!("{repository}/issues"))
        .support_url(format!("{repository}/discussions"))
        .license_type(gtk::License::Gpl30)
        // "Name URL" shows the name as a link.
        .developers([format!(
            "{} {repository}/graphs/contributors",
            i18n.tr("gui-about-contributors")
        )])
        .build();
    about.present(ctx.window().as_ref());
}
