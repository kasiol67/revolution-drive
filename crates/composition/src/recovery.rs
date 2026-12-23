//! No normal services, planner or change dispatch during a recovery review.
use super::{
    Filesystem, GoogleDrive, LocalServices, Localizer, Tokens, TomlAccountRepository,
    TomlSettingsRepository, client_storage, default_settings, http_client, recovery_tokens,
};
use revolution_drive_adapter_sqlite::recovery::{self, Incident, Inventory, Review};
use revolution_drive_application::ports::{AccountRepository, AccountRevision, SettingsRepository};
use std::path::PathBuf;

pub struct Session {
    root: PathBuf,
    accounts: TomlAccountRepository,
    settings: TomlSettingsRepository,
    tokens: Tokens,
    drive: GoogleDrive,
    valid: AccountRevision,
    report: Option<Review>,
}
impl Session {
    pub fn requires_reconstruction() -> bool {
        revolution_drive_adapter_config::data_dir().is_some_and(|root|client_storage(&root).is_ok() &&
            matches!(Incident::status(&root),Ok(Some(r)) if r.phase=="reconstruction-required"))
    }
    pub fn reconstruct(i18n: &Localizer) -> Result<(), String> {
        let blocked = || i18n.tr("recovery-blocked");
        let root = revolution_drive_adapter_config::data_dir().ok_or_else(blocked)?;
        client_storage(&root).map_err(|_| blocked())?;
        TomlSettingsRepository::in_config_dir(default_settings(i18n)?)
            .ok_or_else(blocked)?
            .load()
            .map_err(|_| blocked())?;
        recovery::reconstruct(&root).map_err(|_| blocked())
    }
    pub fn available() -> bool {
        revolution_drive_adapter_config::data_dir().is_some_and(|root| {
            client_storage(&root).is_ok()
                && matches!(Incident::status(&root),Ok(Some(r)) if r.phase=="comparison-required")
        })
    }
    async fn gather(&self, i18n: &Localizer) -> Result<Inventory, String> {
        recovery::inventory(
            &self.root,
            &self.accounts,
            &self.settings,
            &self.tokens,
            &self.drive,
            &Filesystem,
        )
        .await
        .map_err(|_| i18n.tr("analysis-incomplete"))
    }
    pub async fn analyze(i18n: &Localizer) -> Result<Self, String> {
        let blocked = || i18n.tr("recovery-blocked");
        if !Self::available() {
            return Err(blocked());
        }
        let accounts = TomlAccountRepository::in_config_dir().ok_or_else(blocked)?;
        let valid = accounts.revision().map_err(|_| blocked())?;
        let mut session = Self {
            root: revolution_drive_adapter_config::data_dir().ok_or_else(blocked)?,
            accounts,
            valid,
            settings: TomlSettingsRepository::in_config_dir(default_settings(i18n)?)
                .ok_or_else(blocked)?,
            tokens: recovery_tokens(i18n)?,
            drive: GoogleDrive::new(http_client()),
            report: None,
        };
        session.settings.load().map_err(|_| blocked())?;
        let inputs = session.gather(i18n).await?;
        session.report = Some(recovery::compare(&session.root, inputs).map_err(|_| blocked())?);
        Ok(session)
    }
    pub fn details(&mut self, i18n: &Localizer) -> String {
        let Some(report) = self.report.as_mut() else {
            return i18n.tr("recovery-blocked");
        };
        let (accounts, matched) = report.coverage();
        let (r, count) = report.details();
        let when = r
            .captured_at
            .and_then(|v| std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(v)))
            .map(|t| i18n.date_time(t))
            .unwrap_or_else(|| "-".into());
        i18n.tr_args(
            "analysis-report",
            [
                ("incident", r.incident.clone().into()),
                ("revision", r.revision.to_string().into()),
                ("date", when.into()),
                ("rejected", r.rejected.len().to_string().into()),
                ("accounts", accounts.to_string().into()),
                ("verified", matched.to_string().into()),
                ("differences", count.to_string().into()),
            ],
        )
    }
    pub fn ready(&self) -> bool {
        self.report.as_ref().is_some_and(Review::ready)
    }
    pub async fn approve(mut self, i18n: &Localizer) -> Result<(), String> {
        let blocked = || i18n.tr("analysis-incomplete");
        let inputs = self.gather(i18n).await?;
        let _guard = self.accounts.begin_change().map_err(|_| blocked())?;
        if !(self.valid)()
            || !inputs.matches_settings(&self.settings.load().map_err(|_| blocked())?)
        {
            return Err(blocked());
        }
        self.report
            .take()
            .ok_or_else(blocked)?
            .approve(&self.root, inputs)
            .map_err(|_| blocked())?;
        if let Some(message) = LocalServices::pause_status(i18n) {
            return Err(message);
        }
        Ok(())
    }
}
