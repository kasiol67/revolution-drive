# Revolution Drive · Localization

**Required for 0.1.0.** Ship complete US English (`en-US`) and Polish (`pl`) translations. Preserve the existing Spanish (`es`) and Brazilian Portuguese (`pt-BR`) catalogs. Users must be able to select a language before signing in. Contributors can add a language with a single Fluent catalog. Verify implementation against the current Revolution Drive checkout.

## Repository language

Write source code, identifiers, comments, test descriptions, build scripts, configuration, documentation, commit messages and PRs in English. Use Polish with the project owner and the user's language in other chats, as required by [AGENTS.md](../AGENTS.md). The language of a conversation does not determine repository wording or the application's locale.

Keep translated strings in Fluent resources. Use English comments in every catalog to explain context and variables. Generate localized desktop and AppStream values from the same translation inputs. Preserve proper names, filenames, original notices and multilingual test data. Screenshots may show a translated UI. Keep surrounding documentation in English and refer to message IDs when discussing a specific translation.

## Sources and responsibilities

| Location in the application repository | Responsibility |
| --- | --- |
| `crates/i18n/locales/en-US/main.ftl` | English reference and final fallback. Define the message IDs, attributes, variable names and translator context here. |
| `crates/i18n/locales/pl/main.ftl` | Complete Polish wording, including the first sign-in screen, notifications and accessible names. |
| `crates/i18n/locales/<language-tag>/main.ftl` | One UTF-8 Fluent catalog per language. Maintain the same public messages and named arguments across all shipped languages. |
| `crates/i18n/src/lib.rs` | Share locale selection, lookup, fallback and formatting across the GUI, CLI and notification service. |
| [Interface guide](interface.md) and [sync rules](synchronization.md) | Define what each action does and what the user must understand before choosing it. A translation cannot change an operation. |

The shared loader discovers embedded catalogs. Extend the [catalog contract](../crates/i18n/tests/catalogs.rs) with each new safety message. Work from Revolution Drive's own checkout. Record the actual module and test locations in the architecture and test maps.

### Using the documentation examples

The [English examples](examples/locales/en-US/main.ftl) and [Polish examples](examples/locales/pl/main.ftl) are partial catalogs. They cover the documented screens and are excluded from application builds. Merge relevant messages by ID into full production catalogs. Preserve unrelated messages, remove obsolete prompts and check every call site. Never replace a complete catalog with a sample. Once the production catalogs cover these examples, update the links and retire the samples in the same PR.

| Message ID | What the translator needs to know |
| --- | --- |
| `gui-add-account` | Accessible name of the **+** button in the account switcher. |
| `gui-files-left` | `$count` is numeric. Use the plural forms appropriate for the language. |
| `gui-deselect-title` | The application supplies the original folder name in `{ $name }`. The translator chooses word order and quotation marks. |
| `gui-export-replace-body` | `{ $format }` is the real export format. Warn about the effect on collaborators and potential formatting loss. |
| `gui-language-system` | Choosing this option restores automatic language selection across accounts. |

The [regular-file choices](interface.md#3-problems-and-conflicts) require localized consequences and protection of displaced bytes. A translation alone never authorizes an action.

## Selection and fallback

Follow [language preferences](interface.md#7-language-preferences). Use one setting per local installation and user profile, shared across accounts. Store a canonical language tag for a manual selection. An unset preference means **System default**. Save the choice locally, outside synchronized folders. Apply it consistently to new GUI, CLI and background processes. A restart is acceptable in 0.1.0. Explain when the change takes effect.

1. Prefer a valid, available manual choice. If the stored catalog has disappeared, return to **System default** without altering any account.
2. In automatic mode, read the system locale on startup. Normalize POSIX spellings such as `pl_PL.UTF-8` to `pl-PL`. Match the exact tag first, then its base language, then a deterministic regional default for the language when available. Resolve English to `en-US` and Portuguese to `pt-BR` when no closer match exists. Never rely on filesystem enumeration order.
3. Use `en-US` for an invalid, empty or unsupported system locale. Resolve missing or unformattable messages individually against `en-US`. Keep other messages in the selected language. Report only the failed ID and locale in diagnostics.
4. If a necessary warning cannot be rendered in either catalog, disable the affected action and show a localized error. Never present an unexplained destructive operation. Runtime fallback cannot excuse an incomplete production catalog in CI.

| Input | Expected effective language with the four initial catalogs |
| --- | --- |
| System `pl_PL.UTF-8` or `pl-PL` | `pl`, including the first sign-in screen |
| System `en-GB`, `C` or an unsupported tag | `en-US` |
| System `es-MX` or `pt-PT` | `es` or `pt-BR`, respectively |
| Manual `pl` on an English desktop | `pl` until the user restores automatic selection |
| Manual `en-US` on a Polish desktop, then **System default** | `en-US`, then `pl` |

## Catalog discovery and safe rendering

- Replace the handwritten `SUPPORTED` list with the embedded Fluent loader's `Loader::locales()`. Discover complete production catalogs at build time. Validate language tags and reject duplicates after normalization. Track directory additions, removals and content changes for incremental builds. Use a stable order in the selector. Compare the embedded language set against the production tree in tests.
- Embed the full catalog set in the application for both Flatpak architectures. Keep examples, generated test catalogs and unfinished work outside the production tree. A new locale becomes available in the next build that includes it. Installing a separate loose file beside the Flatpak has no effect.
- Use message IDs for all application-owned UI text, tooltips, accessible names, CLI help and human-readable output, errors, dialogs, tray actions and notifications. Translate complete sentences. Use named arguments for data, numeric selectors for counts and locale-aware formatting for dates and quantities. Keep CLI flags, machine-readable output, error codes, account identifiers and stored policies stable.
- Treat values as data. Render names as plain text in GTK or escape them for the target markup context. Keep credentials, authorization responses and raw provider errors out of translations and formatting arguments. Never use translated labels as action keys, file identities or database values.
- Review every new or changed message in all shipped catalogs in the same PR. Check meaning as well as key parity. In particular, keep exclusion, moving to Trash, resolving a conflict and overwriting a Google document clearly distinct. Old wording must never offer to keep excluded copies or imply built-in credentials.

## Add a language

1. Branch from `dev`. For German, copy the full `crates/i18n/locales/en-US/main.ftl` to `crates/i18n/locales/de/main.ftl`. Use an appropriate BCP 47 tag for your language.
2. Translate the values in UTF-8. Keep IDs, attribute names, references and named arguments intact. Adapt plural branches to the target language and keep one default branch marked with `*`. Preserve technical date directives. Add English context notes only where needed.
3. Check long labels, keyboard access and the meaning of sign-in, exclusion, conflict, Trash and overwrite warnings. Check that the **System default** option is understandable before a user connects an account.
4. Open a PR targeting `dev` with the catalog. Review the CI report for the exact ID and locale of any issue. Maintainers handle any required integration and generated metadata. Adding a translation requires no Rust edit, workflow edit, Google account or local Flatpak build.

## Safety message contract

All four shipped catalogs include initial copy for the [planned views](interface.md#8-required-protection-and-recovery-views). Keep stable IDs independent of approval tokens. Render numeric counts with Fluent plural rules and format byte arguments with binary units. Keep paths, account details and document contents out of notifications.

| Message group | Acceptance |
| --- | --- |
| mass-* | Preserve [approved actions](mass-change-protection.md#alert-and-actions), including the exact Polish labels, distinct-file count and elapsed time. Distinguish overlapping categories, each count and limit, the observation window, all triggered rules and unavailable historical data. The notification takes no private arguments. |
| recovery-* | Explain [paused recovery](sqlite-recovery.md#review-and-resume) even at zero differences. Keep approval separate from ordinary Resume. |
| history-* | Explain [plaintext storage and restore effects](versioning.md), including watched destinations. |
| space-* | Display [required, available and missing capacity](storage-management.md#settings-and-notifications), preserving the current file. |

LC01 and the catalog rendering fixture cover resources only. Verify truncation, assistive labels, dismissal, re-rendering after restart and no operation replay in the actual clients before closing the UI and localization gaps.

## Phase 3.1 messages

Use Fluent in en-US, pl, es and pt-BR. Replace the reconstruction offer with [reconfiguration guidance](sqlite-recovery.md#when-no-backup-is-usable) only after confirmed loss. Distinguish an unavailable location, no matching backups and rejected copies. Name the required new empty location and explain what happens to old files. Keep the wording for first setup and Add account separate.

For [notifications](interface.md#notifications-and-system-tray-behavior), translate group counts, failed versus unconfirmed uploads, remaining choices, reminder settings and accessible tray states. Use neutral desktop summaries and private details. Test Polish plural forms including 1, 2, 5, 12 and 22. Rendering, switching languages or following a notification must never decide a conflict, retry a transfer or acknowledge a safety incident.

## Verification

Apply [selection](test-selection.md) to each edit and run the [complete suite](tests.md#run-after-every-change) for acceptance. The [localization cases LC01 through LC08](tests.md#localization-tests) are mandatory parts of that suite. CI independently repeats it for every PR revision and every push to `dev`. A change to a shipped catalog counts as a [packaging input](github.md#workflow-selection). Apply the [installed package checks](flatpak.md#language-checks-for-installed-bundles) to each actual bundle.

## Phase 3.2 diagnostics and review

Use stable message and action IDs for the [six sections](diagnostics.md#six-sections), backup selection and rescan, interval status, durable choices, review counts, explanation of disabled actions, partial availability, range selection, preview, export and cancellation. Render the human summary in the selected language. Use the same privacy policy in every locale. Diagnostic JSON keys and journal protocol values are stable and independent of translations.

Do not store rendered strings as decisions or consent. Test 0, 1, 2, 3, 5, 12 and 22 remaining files, time zone boundaries, screen-reader announcements, keyboard defaults, filtering, restart and locale changes on unapproved evidence. Test all four catalogs, including failures before the database opens. Follow [the desktop scenarios](recovery-tests.md#desktop-and-export).

## Phase 3.2.2 messages

Use Fluent in `en-US`, `pl`, `es` and `pt-BR` for the [temporary file switch and pattern editor](temporary-files.md), validation, restore defaults, review consequences, stale decisions and retry instructions. Reuse existing messages with the same meaning. Preserve user-entered filename patterns literally and render filenames as data. Verify accessibility, keyboard use, fallback and restart with the [new matrix](phase-3.2.2-tests.md).

## References

[Fluent variables](https://projectfluent.org/fluent/guide/variables.html) · [Plural selectors](https://projectfluent.org/fluent/guide/selectors.html) · [Static resource loading](https://docs.rs/fluent-templates/0.15.1/fluent_templates/) · [Loader API](https://docs.rs/fluent-templates/0.15.1/fluent_templates/trait.Loader.html)

The profile setup action, automatic protection status, recovery analysis and review controls use the same four Fluent catalogs. Keep incident IDs opaque and format capture dates with the selected locale. The interactive CLI confirmation token APPROVE is a fixed protocol input. Enter without that token leaves recovery paused.

For the read-only incident view, translate detection time, affected account count, directions, revision, folder count and the warning for limited history in all four catalogs. Do not send this detail through desktop notifications. Use only a neutral warning and opaque activation token there.
