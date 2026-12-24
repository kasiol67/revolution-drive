//! Local inspection is independent of normal service startup and authorization.
//! The export model deliberately cannot carry private event or backup fields.
use super::{Localizer, active_data, active_settings};
use revolution_drive_adapter_sqlite::{recovery, segments};
use revolution_drive_application::ports::AccountRepository;
use rustix::fs::{self, Mode, OFlags};
use serde::Serialize;
use std::{
    fs::File,
    io::{Cursor, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
#[derive(Default, Debug)]
pub struct View {
    pub db: Option<recovery::Health>,
    pub journal: Option<segments::Status>,
    pub checked: u64,
    private: bool,
}
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn inspect() -> View {
    let root = active_data();
    View {
        db: root.as_deref().and_then(|path| recovery::health(path).ok()),
        journal: root.as_deref().and_then(|path| segments::status(path).ok()),
        checked: now(),
        private: false,
    }
}
pub fn manual(lang: &Localizer) -> bool {
    super::LocalServices::new(lang).is_ok_and(|s| s.state.create_backup().is_ok())
}
pub fn select(id: &str) -> bool {
    active_data().is_some_and(|root| recovery::choose(&root, id).is_ok())
}
pub fn date(lang: &Localizer, utc: u64) -> String {
    std::time::UNIX_EPOCH
        .checked_add(std::time::Duration::from_secs(utc))
        .map(|d| lang.date_time(d))
        .unwrap_or_else(|| lang.tr("diag-unavailable"))
}
impl View {
    /// Local disclosure requires its own deliberate user action. A report
    /// never calls this or depends on credentials.
    pub async fn reveal(&mut self) -> bool {
        let Some(db) = &self.db else { return false };
        if db.state.is_none() || db.recovery {
            return false;
        }
        let Some(repo) = super::TomlAccountRepository::in_config_dir() else {
            return false;
        };
        let Ok(revision) = repo.revision() else {
            return false;
        };
        let Ok(accounts) = repo.list() else {
            return false;
        };
        let Some(path) = revolution_drive_adapter_config::credentials_dir() else {
            return false;
        };
        let Ok(vault) = super::KeyringCredentialStore::new(path) else {
            return false;
        };
        for a in &accounts {
            if !matches!(vault.has_access(&a.id).await, Ok(true)) {
                return false;
            }
        }
        if !revision() {
            return false;
        }
        if let Some(j) = self.journal.as_mut() {
            for event in &mut j.events {
                if !accounts.iter().any(|a| a.id.as_str() == event.account) {
                    event.account.clear();
                    event.path.clear();
                }
            }
        }
        self.private = true;
        true
    }
    pub fn lines(&self, lang: &Localizer) -> Vec<(u64, String, String, String, String)> {
        self.journal
            .iter()
            .flat_map(|j| &j.events)
            .map(|ev| {
                let (who, path) = if self.private {
                    (ev.account.clone(), ev.path.clone())
                } else {
                    Default::default()
                };
                let action = lang.tr(&format!("diag-{}", ev.kind));
                let key = match ev.result {
                    "held" => "blocked",
                    "saved" => "recorded",
                    other => other,
                };
                let result = lang.tr(&format!("diag-{key}"));
                let line = format!(
                    "{} · {action} · {result}  {who}  {path}",
                    date(lang, ev.utc)
                );
                (ev.utc, who, action, result, line)
            })
            .collect()
    }
    pub fn state(&self, lang: &Localizer) -> String {
        let Some(db) = &self.db else {
            return lang.tr("diag-limited");
        };
        let mut labels = Vec::new();
        for (active, key) in [
            (db.recovery, "recovery-paused"),
            (db.manual, "status-paused"),
            (db.mass, "mass-notification"),
            (db.storage, "recovery-blocked"),
            (
                db.state.is_none() || db.index.is_none() || self.journal.is_none(),
                "diag-limited",
            ),
        ] {
            if active {
                labels.push(lang.tr(key))
            }
        }
        if labels.is_empty() {
            labels.push(lang.tr("diag-stable"))
        }
        labels.join("\n")
    }
    pub fn preview(&self, lang: &Localizer, span: Span) -> Option<Preview> {
        self.build(lang, span).ok()
    }
    fn build(&self, lang: &Localizer, span: Span) -> Result<Preview> {
        let mut events = std::collections::BTreeMap::new();
        let mut errors = Vec::new();
        let mut earliest = None;
        let mut latest = None;
        let mut previous = u64::MAX;
        if let Some(j) = &self.journal {
            if j.partial {
                errors.push("history_truncated");
            }
            for event in &j.events {
                if event.utc > previous && !errors.contains(&"clock_change") {
                    errors.push("clock_change")
                }
                previous = event.utc;
                earliest = Some(earliest.map_or(event.utc, |t: u64| t.min(event.utc)));
                latest = Some(latest.map_or(event.utc, |t: u64| t.max(event.utc)));
                if (span.start..span.end).contains(&event.utc) {
                    let kind = match event.kind {
                        "cursor" => "cursor",
                        "mapping" => "mapping",
                        "name" => "name",
                        "upload" => "upload",
                        "trash" => "trash",
                        "download" => "download",
                        "conflict" => "conflict",
                        _ => "operation",
                    };
                    *events.entry(kind).or_insert(0usize) += 1;
                }
            }
        } else {
            errors.push("journal_unavailable")
        }
        let state = self.db.as_ref().is_some_and(|d| d.state.is_some());
        if !state {
            errors.push("database_unavailable")
        }
        let recovery = self.db.as_ref().is_some_and(|d| d.recovery);
        if recovery {
            errors.push("recovery_pending")
        }
        let desktop = match std::env::var("XDG_CURRENT_DESKTOP").as_deref() {
            Ok("GNOME") => "GNOME",
            Ok("KDE") => "KDE",
            _ => "unknown",
        };
        let report = Export {
            format: 1,
            version: env!("CARGO_PKG_VERSION"),
            os: "Linux",
            os_version: None,
            desktop,
            flatpak: Path::new("/.flatpak-info").is_file(),
            flatpak_version: None,
            from_utc: span.start,
            until_utc: span.end,
            earliest_utc: earliest,
            latest_utc: latest,
            partial: true,
            events,
            errors,
            state_verified: state,
            journal_verified: self.journal.is_some(),
            backups_verified: self.db.as_ref().map(|d| d.backups.len()),
            recovery,
        };
        let coverage = match (earliest, latest) {
            (Some(start), Some(end)) => format!("{} – {}", date(lang, start), date(lang, end)),
            _ => lang.tr("diag-unavailable"),
        };
        let summary = format!(
            "Revolution Drive {}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            report.version,
            self.state(lang),
            span.display(),
            lang.tr_args(
                "diag-total",
                [("count", report.events.values().sum::<usize>().into())]
            ),
            lang.tr_args("diag-coverage", [("dates", coverage.into())]),
            lang.tr("diag-partial"),
            lang.tr("diag-advice"),
            lang.tr("diag-private")
        );
        let json = serde_json::to_string_pretty(&report)?;
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opt = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .unix_permissions(0o600)
            .last_modified_time(zip::DateTime::default());
        for (name, data) in [("summary.txt", &summary), ("diagnostics.json", &json)] {
            archive.start_file(name, opt)?;
            archive.write_all(data.as_bytes())?;
        }
        let bytes = archive.finish()?.into_inner();
        Ok(Preview {
            span,
            summary,
            json,
            bytes,
            stamp: self.stamp(),
        })
    }
    fn stamp(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut digest = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}", self.db).hash(&mut digest);
        self.journal
            .as_ref()
            .map(|j| (j.position, j.first, j.bytes))
            .hash(&mut digest);
        digest.finish().to_string()
    }
}
#[derive(Serialize)]
struct Export {
    format: u8,
    version: &'static str,
    os: &'static str,
    os_version: Option<u32>,
    desktop: &'static str,
    flatpak: bool,
    flatpak_version: Option<u32>,
    from_utc: u64,
    until_utc: u64,
    earliest_utc: Option<u64>,
    latest_utc: Option<u64>,
    partial: bool,
    events: std::collections::BTreeMap<&'static str, usize>,
    errors: Vec<&'static str>,
    state_verified: bool,
    journal_verified: bool,
    backups_verified: Option<usize>,
    recovery: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    start: u64,
    end: u64,
}
impl Span {
    pub fn last(which: u32, at: u64) -> Option<Self> {
        let seconds = *[3600, 86400, 604800].get(which as usize)?;
        let end = at.checked_add(1)?;
        Some(Self {
            start: end.checked_sub(seconds)?,
            end,
        })
    }
    pub fn custom(start: &str, end: &str) -> Option<Self> {
        let time = |text: &str| -> Option<u64> {
            let v = text.trim().parse::<jiff::Timestamp>().ok()?;
            if v.subsec_nanosecond() != 0 {
                return None;
            }
            v.as_second().try_into().ok()
        };
        let (start, end) = (time(start)?, time(end)?);
        (start < end && end <= now().saturating_add(1)).then_some(Self { start, end })
    }
    pub fn display(self) -> String {
        let format = |seconds: u64| {
            jiff::Timestamp::from_second(seconds as i64)
                .map(|v| v.to_string())
                .unwrap_or_default()
        };
        format!("[{}, {}) UTC", format(self.start), format(self.end))
    }
}
pub struct Preview {
    span: Span,
    summary: String,
    json: String,
    bytes: Vec<u8>,
    stamp: String,
}
impl Preview {
    pub fn text(&self) -> String {
        format!(
            "summary.txt\n{}\ndiagnostics.json\n{}",
            self.summary, self.json
        )
    }
    pub fn json(&self) -> &str {
        &self.json
    }
    pub fn save(&self, lang: &Localizer, dst: &Path) -> bool {
        let valid = || {
            let settings = active_settings(lang).map_err(|_| "destination.settings")?;
            if !settings.path().symlink_metadata()?.is_file() {
                return Err("destination.settings".into());
            }
            settings.check_destination(dst.parent().ok_or("destination.parent")?)?;
            let current = inspect().build(lang, self.span)?;
            if self.stamp != current.stamp || self.bytes != current.bytes {
                return Err("preview.changed".into());
            }
            Ok(())
        };
        publish(dst, &self.bytes, valid).is_ok()
    }
}
fn destination(parent: &Path) -> Result<File> {
    if !parent.is_absolute() || parent.canonicalize()? != parent {
        return Err("destination.path".into());
    }
    for path in parent.ancestors() {
        for name in ["archive.json", "installation.json"] {
            if !matches!(path.join(name).symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
            {
                return Err("destination.protected".into());
            }
        }
    }
    let dir = File::from(fs::open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    if !matches!(
        fs::fstatfs(&dir)?.f_type as u32,
        0xef53 | 0x58465342 | 0x9123683e | 0x2fc12fc1 | 0xf2f52010 | 0x01021994
    ) {
        return Err("destination.unverified".into());
    }
    Ok(dir)
}
fn capacity(dir: &File, bytes: usize) -> Result<()> {
    let v = fs::fstatvfs(dir)?;
    if v.f_bavail.checked_mul(v.f_frsize).ok_or("space.limit")?
        < (2 << 30) + (1 << 16) + u64::try_from(bytes)?
    {
        return Err("space.low".into());
    }
    Ok(())
}
fn publish(path: &Path, bytes: &[u8], validate: impl Fn() -> Result<()>) -> Result<()> {
    let name = path.file_name().ok_or("destination.name")?;
    let parent = path.parent().ok_or("destination.parent")?;
    validate()?;
    let dir = destination(parent)?;
    capacity(&dir, bytes.len())?;
    let mut tmp = File::from(fs::openat(
        &dir,
        ".",
        OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    tmp.write_all(bytes)?;
    tmp.sync_all()?;
    validate()?;
    let current = destination(parent)?;
    let identity = |d: &File| -> Result<_> {
        let m = d.metadata()?;
        let mount = fs::statx(d, "", fs::AtFlags::EMPTY_PATH, fs::StatxFlags::MNT_ID)?;
        if mount.stx_mask & fs::StatxFlags::MNT_ID.bits() == 0 || mount.stx_mnt_id == 0 {
            return Err("destination.mount".into());
        }
        Ok((m.dev(), m.ino(), mount.stx_mnt_id))
    };
    if identity(&current)? != identity(&dir)? || tmp.metadata()?.len() != bytes.len() as u64 {
        return Err("destination.changed".into());
    }
    capacity(&dir, 0)?;
    fs::linkat(
        fs::CWD,
        format!("/proc/self/fd/{}", tmp.as_raw_fd()),
        &dir,
        name,
        fs::AtFlags::SYMLINK_FOLLOW,
    )?;
    dir.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs as disk, io::Read};
    fn sample() -> View {
        let mut v = View {
            checked: now(),
            journal: Some(segments::Status::default()),
            ..Default::default()
        };
        v.journal.as_mut().unwrap().events.push(segments::Event {
            utc: v.checked - 5,
            position: 1,
            account: "alice-private@example.invalid".into(),
            path: "/private/location/cloud-id-177/mirror-source/1/9/7/2/*.customer-tmp".into(),
            kind: "https://private.invalid/oauth",
            result: "private-error-42",
        });
        v
    }
    #[test]
    fn u5_four_ranges_exact_zip_and_json() {
        use revolution_drive_application::ports::SettingsRepository;
        let d = tempfile::tempdir().unwrap();
        if std::env::var_os("RD_EXPORT_FIXTURE").is_some() {
            let lang = Localizer::new("en-US");
            let home = std::env::home_dir().unwrap();
            assert!(home.starts_with("/tmp"));
            let settings = active_settings(&lang).unwrap();
            let config = settings.load().unwrap();
            disk::create_dir(&config.sync_root).unwrap();
            settings.save(&config).unwrap();
            let root = active_data().unwrap();
            let state = revolution_drive_adapter_sqlite::Profile::initialize(&root)
                .unwrap()
                .0;
            let data = inspect();
            let range = Span::last(1, data.checked).unwrap();
            let preview = data.preview(&lang, range).unwrap();
            assert!(!preview.save(&lang, &config.sync_root.join("denied.zip")));
            assert!(!preview.save(&lang, &root.join("denied.zip")));
            let destination = d.path().join("export.zip");
            assert!(preview.save(&lang, &destination));
            assert_eq!(disk::read(&destination).unwrap(), preview.bytes);
            assert!(!preview.save(&lang, &destination));
            state.create_backup().unwrap();
            assert!(!preview.save(&lang, &d.path().join("stale.zip")));
            assert!(!d.path().join("stale.zip").exists());
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "diagnostics::tests::u5_four_ranges_exact_zip_and_json",
                "--nocapture",
            ])
            .env("RD_EXPORT_FIXTURE", "1")
            .env("HOME", d.path())
            .env("XDG_CONFIG_HOME", d.path().join("config"))
            .env("XDG_DATA_HOME", d.path().join("data"))
            .env("XDG_CACHE_HOME", d.path().join("cache"))
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let v = sample();
        let lang = Localizer::new("pl");
        let custom = Span::custom("2024-01-01T10:00:00+02:00", "2024-01-01T09:00:00Z").unwrap();
        assert_eq!(custom.end - custom.start, 3600);
        assert!(Span::custom("yesterday", "tomorrow").is_none());
        assert!(Span::custom("2024-01-01T10:00:00Z", "2024-01-01T09:00:00Z").is_none());
        for i in 0..4 {
            let range = Span::last(i, v.checked).unwrap_or(custom);
            let report = v.preview(&lang, range).unwrap();
            let dst = d.path().join(format!("{i}.zip"));
            assert!(!dst.exists());
            publish(&dst, &report.bytes, || Ok(())).unwrap();
            let mut reader = zip::ZipArchive::new(File::open(&dst).unwrap()).unwrap();
            assert_eq!(reader.len(), 2);
            assert!(reader.comment().is_empty());
            for (name, expected) in [
                ("summary.txt", &report.summary),
                ("diagnostics.json", &report.json),
            ] {
                let mut file = reader.by_name(name).unwrap();
                assert!(file.is_file() && file.comment().is_empty());
                assert_eq!(file.unix_mode().unwrap() & 0o777, 0o600);
                let mut text = String::new();
                file.read_to_string(&mut text).unwrap();
                assert_eq!(&text, expected);
                assert!(report.text().contains(&text));
            }
            let json: serde_json::Value = serde_json::from_str(report.json()).unwrap();
            assert_eq!(json["partial"], true);
            assert_eq!(json["events"].as_object().unwrap().is_empty(), i == 3);
            assert_eq!(
                v.preview(&Localizer::new("es"), range).unwrap().json(),
                report.json()
            );
        }
    }
    #[test]
    fn u6_allowlist_and_destination_races() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("out");
        disk::create_dir(&dir).unwrap();
        let v = sample();
        let lang = Localizer::new("en-US");
        let report = v.preview(&lang, Span::last(1, v.checked).unwrap()).unwrap();
        for marker in [
            "alice-private",
            "private/location",
            "cloud-id-177",
            "private.invalid",
            "private-error",
            "mirror-source/",
            "customer-tmp",
            "oauth",
        ] {
            assert!(!report.text().contains(marker));
            assert!(!String::from_utf8_lossy(&report.bytes).contains(marker));
        }
        let json: serde_json::Value = serde_json::from_str(report.json()).unwrap();
        let fields = [
            "format",
            "version",
            "os",
            "os_version",
            "desktop",
            "flatpak",
            "flatpak_version",
            "from_utc",
            "until_utc",
            "earliest_utc",
            "latest_utc",
            "partial",
            "events",
            "errors",
            "state_verified",
            "journal_verified",
            "backups_verified",
            "recovery",
        ];
        assert_eq!(json.as_object().unwrap().len(), fields.len());
        assert!(fields.iter().all(|key| json.get(*key).is_some()));
        let path = dir.join("report.zip");
        let tries = std::cell::Cell::new(0);
        assert!(
            publish(&path, &report.bytes, || {
                tries.set(tries.get() + 1);
                if tries.get() == 2 {
                    return Err("revoked".into());
                }
                Ok(())
            })
            .is_err()
        );
        assert_eq!(tries.get(), 2);
        assert_eq!(disk::read_dir(&dir).unwrap().count(), 0);
        let held = d.path().join("held");
        let checks = std::cell::Cell::new(0);
        assert!(
            publish(&path, &report.bytes, || {
                checks.set(checks.get() + 1);
                if checks.get() == 2 {
                    disk::rename(&dir, &held)?;
                    disk::create_dir(&dir)?
                }
                Ok(())
            })
            .is_err()
        );
        assert_eq!(disk::read_dir(&held).unwrap().count(), 0);
        assert!(!path.exists());
        disk::write(&path, b"existing").unwrap();
        assert!(publish(&path, &report.bytes, || Ok(())).is_err());
        assert_eq!(disk::read(&path).unwrap(), b"existing");
        disk::write(dir.join("archive.json"), b"protected").unwrap();
        assert!(publish(&dir.join("new"), &report.bytes, || Ok(())).is_err());
        assert!(!dir.join("new").exists());
    }
    #[test]
    fn u7_localized_reports_preserve_machine_evidence() {
        let v = sample();
        let range = Span::last(0, v.checked).unwrap();
        let mut summaries = std::collections::BTreeSet::new();
        let mut machine = std::collections::BTreeSet::new();
        for tag in ["en-US", "pl", "pt-BR", "es"] {
            let lang = Localizer::new(tag);
            for count in [0usize, 1, 2, 3, 5, 12, 22] {
                let message = lang.tr_args("review-count", [("count", count.into())]);
                assert!(message.contains(&count.to_string()) && !message.contains("review-count"))
            }
            let p = v.preview(&lang, range).unwrap();
            summaries.insert(p.summary);
            machine.insert(p.json);
        }
        assert_eq!((summaries.len(), machine.len()), (4, 1));
    }
}
