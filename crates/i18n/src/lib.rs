//! Translations shared by the GUI and the CLI, using Fluent (`.ftl` files
//! under `locales/`). English (`en-US`) is the reference and fallback locale.

use std::borrow::Cow;
use std::collections::HashMap;

pub use fluent_templates::fluent_bundle::FluentValue;
use fluent_templates::{LanguageIdentifier, Loader, langid};
use revolution_drive_application::AppError;
use revolution_drive_application::use_cases::{Conflict, ConflictReason, SyncReport};
use revolution_drive_domain::{DomainError, StorageQuota};

fluent_templates::static_loader! {
    static LOCALES = {
        locales: "./locales",
        fallback_language: "en-US",
        // Unicode isolation marks around arguments show up as garbage in terminals.
        customise: |bundle| bundle.set_use_isolating(false),
    };
}

const FALLBACK: LanguageIdentifier = langid!("en-US");

include!(concat!(env!("OUT_DIR"), "/check_tags.rs"));

/// Production catalogs only, in stable language tag order.
pub fn available_languages() -> Vec<LanguageIdentifier> {
    let mut tags: Vec<_> = LOCALES.locales().cloned().collect();
    tags.sort_by_key(ToString::to_string);
    tags
}

fn negotiate(requested: &LanguageIdentifier) -> LanguageIdentifier {
    let tags = available_languages();
    let base = LanguageIdentifier::from_parts(requested.language, None, None, &[]);
    let preferred = match requested.language.as_str() {
        "en" => FALLBACK,
        "pt" => langid!("pt-BR"),
        _ => base.clone(),
    };
    tags.iter()
        .find(|tag| *tag == requested)
        .or_else(|| tags.iter().find(|tag| **tag == base))
        .or_else(|| tags.iter().find(|tag| **tag == preferred))
        .or_else(|| tags.iter().find(|tag| tag.language == requested.language))
        .cloned()
        .unwrap_or(FALLBACK)
}

#[derive(Clone)]
pub struct Localizer {
    lang: LanguageIdentifier,
}

impl Localizer {
    /// Uses the system locale (`LC_ALL`, `LC_MESSAGES`, `LANG`).
    pub fn from_system() -> Self {
        Self::new(&sys_locale::get_locale().unwrap_or_default())
    }

    /// Picks the best supported match for a BCP 47 tag, falling back to English.
    pub fn new(tag: &str) -> Self {
        // POSIX locales look like `pt_BR.UTF-8`.
        let tag = tag
            .split(['.', '@'])
            .next()
            .unwrap_or_default()
            .replace('_', "-");
        let lang = tag
            .parse::<LanguageIdentifier>()
            .ok()
            .as_ref()
            .map(negotiate)
            .unwrap_or(FALLBACK);
        Self { lang }
    }

    pub fn language(&self) -> &LanguageIdentifier {
        &self.lang
    }

    pub fn tr(&self, id: &str) -> String {
        LOCALES.lookup(&self.lang, id)
    }

    pub fn tr_args<'a>(
        &self,
        id: &str,
        args: impl IntoIterator<Item = (&'static str, FluentValue<'a>)>,
    ) -> String {
        let args: HashMap<Cow<'static, str>, FluentValue<'a>> = args
            .into_iter()
            .map(|(k, v)| (Cow::Borrowed(k), v))
            .collect();
        LOCALES.lookup_with_args(&self.lang, id, &args)
    }

    /// User-facing message for an application error.
    pub fn app_error(&self, error: &AppError) -> String {
        let details =
            |id, e: &dyn std::fmt::Display| self.tr_args(id, [("details", e.to_string().into())]);
        match error {
            AppError::AccountNotFound(email) => self.tr_args(
                "error-account-not-found",
                [("email", email.to_string().into())],
            ),
            AppError::SyncInProgress(_) => self.tr("error-sync-in-progress"),
            AppError::PendingUploads(count) => self.tr_args(
                "error-pending-uploads",
                [("count", FluentValue::from(*count))],
            ),
            AppError::FolderExists(path) => self.tr_args(
                "error-folder-exists",
                [("path", path.display().to_string().into())],
            ),
            AppError::LocalFolderMissing(path) => self.tr_args(
                "error-local-folder-missing",
                [("path", path.display().to_string().into())],
            ),
            AppError::MassDeletion { count, .. } => self.tr_args(
                "error-mass-deletion",
                [("count", FluentValue::from(*count))],
            ),
            AppError::MissingCredentials(email) => self.tr_args(
                "error-missing-credentials",
                [("email", email.to_string().into())],
            ),
            AppError::InvalidSyncRoot(path) => self.tr_args(
                "error-invalid-sync-root",
                [("path", path.display().to_string().into())],
            ),
            AppError::NotAFolder(id) => {
                self.tr_args("error-not-a-folder", [("id", id.to_string().into())])
            }
            AppError::Credentials(e) if e.is_committed() => self.tr("error-vault-durability"),
            AppError::Storage(e)
            | AppError::Drive(e)
            | AppError::Auth(e)
            | AppError::Credentials(e)
                if e.is_isolation() =>
            {
                self.tr("error-isolation")
            }
            AppError::Storage(e) => details("error-storage", e),
            AppError::Auth(e) | AppError::Drive(e) | AppError::Credentials(e) if e.is_locked() => {
                self.tr("gui-keyring-body")
            }
            AppError::Auth(_) | AppError::Credentials(_) => self.tr("error-auth"),
            AppError::Drive(e) if e.is_revoked() => self.tr("error-auth"),
            AppError::Drive(e) => details("error-drive", e),
        }
    }

    /// Size in the units Google uses: powers of 1024 labeled KB, MB, GB, TB.
    pub fn bytes(&self, bytes: u64) -> String {
        const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
        #[allow(clippy::cast_precision_loss)] // Display only.
        let mut value = bytes as f64;
        let mut unit = 0;
        while value >= 1024.0 && unit < UNITS.len() - 1 {
            value /= 1024.0;
            unit += 1;
        }
        // One decimal for small values ("1.5 GB"), none for large ones ("15 GB").
        let number = if unit > 0 && value < 10.0 && value.fract() >= 0.05 {
            format!("{value:.1}").replace('.', &self.tr("decimal-separator"))
        } else {
            format!("{value:.0}")
        };
        format!("{number} {}", UNITS[unit])
    }

    pub fn quota(&self, quota: &StorageQuota) -> String {
        let used = ("used", self.bytes(quota.usage).into());
        match (quota.limit, quota.available()) {
            (Some(limit), Some(free)) => self.tr_args(
                "quota-used",
                [
                    used,
                    ("total", self.bytes(limit).into()),
                    ("free", self.bytes(free).into()),
                ],
            ),
            _ => self.tr_args("quota-used-unlimited", [used]),
        }
    }

    /// What a sync did, e.g. "3 downloaded (1.2 MB), 1 uploaded (40 KB)".
    pub fn sync_summary(&self, report: &SyncReport) -> String {
        let count = |id: &str, n: usize| self.tr_args(id, [("count", FluentValue::from(n))]);
        let sized = |id: &str, n: usize, bytes: u64| {
            self.tr_args(
                id,
                [
                    ("count", FluentValue::from(n)),
                    ("bytes", self.bytes(bytes).into()),
                ],
            )
        };
        let mut parts = Vec::new();
        if report.downloaded > 0 {
            parts.push(sized(
                "sync-part-downloaded",
                report.downloaded,
                report.downloaded_bytes,
            ));
        }
        if report.uploaded > 0 {
            parts.push(sized(
                "sync-part-uploaded",
                report.uploaded,
                report.uploaded_bytes,
            ));
        }
        for (id, n) in [
            ("sync-part-moved", report.moved + report.moved_in_drive),
            ("sync-part-removed", report.removed),
            ("sync-part-trashed", report.trashed),
            ("sync-part-copies", report.conflict_copies.len()),
            ("sync-part-delayed", report.delayed),
        ] {
            if n > 0 {
                parts.push(count(id, n));
            }
        }
        if parts.is_empty() {
            return self.tr("sync-part-nothing");
        }
        parts.join(", ")
    }

    /// Local date and time, in the format the translation chooses (`date-format`,
    /// strftime syntax).
    pub fn date_time(&self, time: std::time::SystemTime) -> String {
        let format = self.tr("date-format");
        jiff::Timestamp::try_from(time)
            .map(|t| {
                t.to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime(&format)
                    .to_string()
            })
            .unwrap_or_default()
    }

    /// Short explanation of why an item was left alone.
    pub fn conflict_reason(&self, reason: ConflictReason) -> String {
        self.tr(match reason {
            ConflictReason::TypeClash => "conflict-type-clash",
            ConflictReason::ReadOnly => "conflict-read-only",
            ConflictReason::LocalVersion => "conflict-local-version",
            ConflictReason::RemoteDeletion => "conflict-remote-deletion",
            ConflictReason::DeletionUnconfirmed => "conflict-deletion-unconfirmed",
            ConflictReason::CannotDelete => "conflict-cannot-delete",
        })
    }

    /// One line about an item left alone, for logs and the command line.
    pub fn conflict_line(&self, conflict: &Conflict) -> String {
        format!(
            "{}: {}",
            self.conflict_reason(conflict.reason),
            conflict.path.display()
        )
    }

    /// User-facing message for a domain error.
    pub fn domain_error(&self, error: &DomainError) -> String {
        match error {
            DomainError::InvalidEmail(raw) => {
                self.tr_args("error-invalid-email", [("email", raw.clone().into())])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use super::*;

    #[test]
    fn negotiates_supported_locale() {
        for (tag, expected) in [
            ("pl_PL.UTF-8", "pl"),
            ("pl-PL", "pl"),
            ("pl", "pl"),
            ("invalid!", "en-US"),
            ("pt-BR", "pt-BR"),
            ("pt_BR.UTF-8", "pt-BR"),
            ("pt-PT", "pt-BR"),
            ("es-MX", "es"),
            ("en-GB", "en-US"),
            (
                "de-DE",
                if LOCALES.locales().any(|id| id == &langid!("de")) {
                    "de"
                } else {
                    "en-US"
                },
            ),
            ("qzz-ZZ", "en-US"),
            ("C", "en-US"),
            ("", "en-US"),
        ] {
            // An added regional catalog takes precedence over the initial
            // four catalogs' fallback, including in incremental build tests.
            let normalized = tag.split('.').next().unwrap().replace('_', "-");
            let base = normalized.split('-').next().unwrap();
            let available = available_languages()
                .into_iter()
                .map(|id| id.to_string())
                .collect::<BTreeSet<_>>();
            let expected = if available.contains(&normalized) {
                normalized.clone()
            } else if available.contains(base) {
                base.to_string()
            } else if expected.split('-').next() == Some(base) && available.contains(expected) {
                expected.to_string()
            } else {
                available
                    .iter()
                    .find(|id| id.starts_with(&format!("{base}-")))
                    .cloned()
                    .unwrap_or_else(|| "en-US".to_owned())
            };
            assert_eq!(
                Localizer::new(tag).language().to_string(),
                expected,
                "{tag:?}"
            );
        }
    }

    #[test]
    fn translates_with_arguments() {
        let pt = Localizer::new("pt-BR");
        assert_eq!(
            pt.tr_args("error-account-not-found", [("email", "ana@x.com".into())]),
            "Nenhuma conta com o e-mail ana@x.com."
        );
    }

    #[test]
    fn formats_dates_per_locale() {
        let time =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_761_000_000);
        let pt = Localizer::new("pt-BR").date_time(time);
        let en = Localizer::new("en-US").date_time(time);
        assert_eq!(pt.len(), "20/10/2025 19:40".len(), "{pt}");
        assert!(pt.contains("/2025"), "{pt}");
        assert!(en.starts_with("2025-10-"), "{en}");
        let local = jiff::Timestamp::try_from(time)
            .unwrap()
            .to_zoned_datetime(jiff::tz::TimeZone::system());
        assert_eq!(
            Localizer::new("pl").date_time(time),
            local.strftime("%d.%m.%Y %H:%M").to_string()
        );
    }

    #[test]
    fn formats_sizes_per_locale() {
        let (en, pt) = (Localizer::new("en-US"), Localizer::new("pt-BR"));
        assert_eq!(Localizer::new("pl").bytes(1536), "1,5 KB");
        assert_eq!(en.bytes(0), "0 B");
        assert_eq!(en.bytes(1536), "1.5 KB");
        assert_eq!(pt.bytes(1536), "1,5 KB");
        assert_eq!(pt.bytes(5 << 30), "5 GB");
        assert_eq!(pt.bytes(15 << 30), "15 GB");
        assert_eq!(
            pt.quota(&StorageQuota {
                usage: 3 << 29,
                limit: Some(15 << 30)
            }),
            "1,5 GB de 15 GB usados (14 GB livres)"
        );
        assert_eq!(
            en.quota(&StorageQuota {
                usage: 10,
                limit: None
            }),
            "10 B used"
        );
    }

    #[test]
    fn embedded_locales_match_production_tree() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/locales");
        let mut disk: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        disk.sort();
        let languages = available_languages();
        let embedded: Vec<_> = languages.iter().map(ToString::to_string).collect();
        assert_eq!(embedded, disk);
        for tag in languages {
            assert_eq!(Localizer::new(&tag.to_string()).language(), &tag);
        }
    }

    #[test]
    fn formats_files_left() {
        let en = Localizer::new("en-US");
        let pl = Localizer::new("pl");
        for (count, english, polish) in [
            (0, "0 files remaining", "Pozostało 0 plików"),
            (1, "1 file remaining", "Pozostał 1 plik"),
            (2, "2 files remaining", "Pozostały 2 pliki"),
            (5, "5 files remaining", "Pozostało 5 plików"),
            (12, "12 files remaining", "Pozostało 12 plików"),
            (21, "21 files remaining", "Pozostało 21 plików"),
            (22, "22 files remaining", "Pozostały 22 pliki"),
            (112, "112 files remaining", "Pozostało 112 plików"),
        ] {
            for (localizer, expected) in [(&pl, polish), (&en, english)] {
                assert_eq!(
                    localizer.tr_args("gui-files-left", [("count", FluentValue::from(count))]),
                    expected
                );
            }
        }
    }

    #[test]
    fn renders_names_and_formats_literally() {
        let name = r#"Łódź "A" & <b>B</b>"#;
        for (tag, title, prefix, suffix) in [
            (
                "pl",
                format!("Wykluczenie folderu „{name}”"),
                "Aplikacja przekonwertuje ",
                " z powrotem i zastąpi całą treść oryginalnego dokumentu Google. Zmianę zobaczą także osoby, którym go udostępniono. Część formatowania lub funkcji może zostać utracona.",
            ),
            (
                "en-US",
                format!("Exclude folder “{name}”"),
                "The app will convert the ",
                " file back and replace the entire contents of the original Google document. People who have access to the document will see this change too. Some formatting or features may be lost.",
            ),
        ] {
            let localizer = Localizer::new(tag);
            assert_eq!(
                localizer.tr_args("gui-deselect-title", [("name", name.into())]),
                title
            );
            for format in ["DOCX", "XLSX", "PPTX"] {
                assert_eq!(
                    localizer.tr_args("gui-export-replace-body", [("format", format.into())]),
                    format!("{prefix}{format}{suffix}")
                );
            }
        }
    }

    fn message_ids(locale: &str) -> BTreeSet<String> {
        let path = format!("{}/locales/{locale}/main.ftl", env!("CARGO_MANIFEST_DIR"));
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter_map(|line| line.split_once(" =").map(|(id, _)| id))
            .filter(|id| id.starts_with(|c: char| c.is_ascii_lowercase()))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn all_locales_define_the_same_messages() {
        let reference = message_ids("en-US");
        for locale in available_languages().iter().map(ToString::to_string) {
            assert_eq!(
                message_ids(&locale),
                reference,
                "messages differ in {locale}"
            );
        }
    }
}
