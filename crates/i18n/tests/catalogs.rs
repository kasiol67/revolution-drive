use fluent_syntax::{
    ast::{CallArguments, Entry, Expression, InlineExpression, Pattern, PatternElement},
    parser,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

type Signature = BTreeMap<String, BTreeMap<Option<String>, Usage>>;

#[derive(Default, Debug, PartialEq, Eq)]
struct Usage {
    args: BTreeSet<String>,
    refs: BTreeSet<String>,
}

impl Usage {
    fn pattern(&mut self, pattern: &Pattern<&str>) {
        for element in &pattern.elements {
            if let PatternElement::Placeable { expression } = element {
                self.expression(expression);
            }
        }
    }

    fn expression(&mut self, exp: &Expression<&str>) {
        match exp {
            Expression::Inline(value) => self.inline(value),
            Expression::Select { selector, variants } => {
                self.inline(selector);
                for variant in variants {
                    self.pattern(&variant.value);
                }
            }
        }
    }

    fn arguments(&mut self, call: &str, args: &CallArguments<&str>) {
        let mut keys = args
            .named
            .iter()
            .map(|value| value.name.name)
            .collect::<Vec<_>>();
        keys.sort_unstable();
        self.args.insert(format!(
            "@{}({},{})",
            call,
            args.positional.len(),
            keys.join(",")
        ));
        for value in &args.positional {
            self.inline(value);
        }
        for value in &args.named {
            self.inline(&value.value);
        }
    }

    fn inline(&mut self, value: &InlineExpression<&str>) {
        use InlineExpression::*;
        match value {
            VariableReference { id } => {
                self.args.insert(id.name.to_owned());
            }
            MessageReference { id, attribute } => {
                self.refs.insert(format!(
                    "{}{}",
                    id.name,
                    attribute
                        .as_ref()
                        .map(|a| format!(".{}", a.name))
                        .unwrap_or_default()
                ));
            }
            TermReference {
                id,
                attribute,
                arguments,
            } => {
                self.refs.insert(format!(
                    "-{}{}",
                    id.name,
                    attribute
                        .as_ref()
                        .map(|a| format!(".{}", a.name))
                        .unwrap_or_default()
                ));
                if let Some(args) = arguments {
                    self.arguments(&format!("-{}", id.name), args);
                }
            }
            Placeable { expression } => self.expression(expression),
            FunctionReference { id, arguments } => {
                self.arguments(id.name, arguments);
                if !matches!(id.name, "NUMBER" | "DATETIME") {
                    self.refs.insert("@invalid-function".into());
                }
            }
            StringLiteral { .. } | NumberLiteral { .. } => {}
        }
    }
}

fn inspect(text: &str) -> Result<Signature, String> {
    let parsed = parser::parse(text).map_err(|(_, errors)| {
        format!(
            "line {}",
            text[..errors[0].pos.start].lines().count().max(1)
        )
    })?;
    let mut ids = Signature::new();
    for entry in parsed.body {
        let (id, attrs, value) = match entry {
            Entry::Message(m) => (m.id.name.to_owned(), m.attributes, m.value),
            Entry::Term(t) => (format!("-{}", t.id.name), t.attributes, Some(t.value)),
            _ => continue,
        };
        let mut patterns = BTreeMap::new();
        if let Some(value) = value {
            let mut usage = Usage::default();
            usage.pattern(&value);
            patterns.insert(None, usage);
        }
        for attr in attrs {
            let mut usage = Usage::default();
            usage.pattern(&attr.value);
            if patterns
                .insert(Some(attr.id.name.to_owned()), usage)
                .is_some()
            {
                return Err(id);
            }
        }
        if ids.insert(id.clone(), patterns).is_some() {
            return Err(id);
        }
    }
    for (id, patterns) in &ids {
        for reference in patterns.values().flat_map(|usage| &usage.refs) {
            let (name, attr) = reference
                .split_once('.')
                .map_or((reference.as_str(), None), |(n, a)| (n, Some(a.to_owned())));
            if !ids
                .get(name)
                .is_some_and(|target| target.contains_key(&attr))
            {
                return Err(id.clone());
            }
        }
    }
    Ok(ids)
}

fn check(lang: &str, text: &str, reference: &Signature) -> Result<(), String> {
    let found = inspect(text).map_err(|reason| format!("{lang}/main.ftl {reason}"))?;
    for id in reference.keys().chain(found.keys()) {
        if reference.get(id) != found.get(id) {
            return Err(format!("{lang}/main.ftl {id}"));
        }
    }
    Ok(())
}

#[test]
fn lc01_catalog_contract() {
    let reference = inspect(include_str!("../locales/en-US/main.ftl"))
        .unwrap_or_else(|error| panic!("LC01 en-US/main.ftl {error}"));
    let mut tags = BTreeSet::new();
    for entry in fs::read_dir("locales").unwrap() {
        let path = entry.unwrap().path();
        let tag = path.file_name().unwrap().to_str().unwrap();
        check(
            tag,
            &fs::read_to_string(path.join("main.ftl")).unwrap(),
            &reference,
        )
        .unwrap_or_else(|error| panic!("LC01 {error}"));
        tags.insert(tag.to_string());
    }
    for tag in ["en-US", "pl", "es", "pt-BR"] {
        assert!(tags.contains(tag))
    }
    assert!(inspect("item = { UNKNOWN($name) }\n").is_err());
    let function = "item = { NUMBER($count, minimumFractionDigits: 2) }\n";
    let signature = inspect(function).unwrap();
    let changed = function.replace("minimumFractionDigits", "wrongArgument");
    assert_eq!(
        check("pl", &changed, &signature).unwrap_err(),
        "pl/main.ftl item"
    );
    let good = "item = { $name }\n    .label = Item\nnext = { item }\n";
    let signature = inspect(good).unwrap();
    assert!(inspect("-brand = Drive\nlabel = { -brand }\n").is_ok());
    assert!(inspect("label = { -missing-term }\n").is_err());
    let polish = include_str!("../locales/pl/main.ftl");
    let broken = polish
        .lines()
        .map(|line| {
            if line.starts_with("gui-deselect-title =") {
                line.replace("$name", "$renamed")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        check("pl", &broken, &reference).unwrap_err(),
        "pl/main.ftl gui-deselect-title"
    );
    for bad in [
        format!("{good}bad = {{"),
        format!("{good}item = Again"),
        format!("{good}extra = Added"),
        good.replace("next = { item }\n", ""),
        good.replace("{ item }", "{ unknown }"),
        good.replace("{ item }", "{ item.missing }"),
        good.replace("{ item }", "{ item.label }"),
        good.replace("$name", "$other"),
        good.replace(
            "{ $name }\n    .label = Item",
            "Item\n    .label = { $name }",
        ),
        good.replace("item = { $name }", "item ="),
        good.replace(".label", ".value"),
    ] {
        let error = check("zz", &bad, &signature).unwrap_err();
        assert!(error.starts_with("zz/main.ftl "));
    }
}

#[test]
fn protection_messages_preserve_review_choices_and_private_notifications() {
    use revolution_drive_i18n::Localizer;

    for tag in ["en-US", "pl", "es", "pt-BR"] {
        let locale = Localizer::new(tag);
        let source = fs::read_to_string(format!("locales/{tag}/main.ftl")).unwrap();
        let signature = inspect(&source).unwrap();
        assert!(!signature.contains_key("backup-create") && !signature.contains_key("diag-manual"));
        let notification = &signature["mass-notification"][&None];
        assert!(notification.args.is_empty() && notification.refs.is_empty());
        for id in [
            "mass-held",
            "problem-deletions",
            "mass-detected",
            "mass-limited",
            "mass-unavailable",
            "mass-all",
            "mass-content",
            "mass-deletions",
            "mass-renames",
            "mass-extensions",
            "mass-notification",
            "recovery-paused",
            "recovery-keep",
            "recovery-approve",
            "review-queued",
            "temporary-title",
            "temporary-help",
            "temporary-patterns",
            "temporary-reset",
            "temporary-invalid",
            "temporary-saved",
            "temporary-failed",
            "review-search",
            "review-queued-local",
            "review-queued-drive",
            "review-queued-both",
            "review-queued-later",
            "recovery-blocked",
            "profile-create",
            "profile-needed",
            "diag-automatic",
            "diag-point",
            "diag-audit",
            "diag-active",
            "diag-snapshot-size",
            "diag-allocated",
            "diag-incident-files",
            "diag-incident-allocated",
            "diag-reserved-here",
            "diag-reserved-volume",
            "diag-space-shortfall",
            "diag-wal",
            "diag-growth",
            "diag-pinned",
            "diag-interrupted-trial",
            "diag-incomplete-copy",
            "diag-retention-waiting",
            "backup-failed",
            "problem-schedule",
            "problem-schedule-detail",
            "diag-protection-deferred",
            "diag-protection-held",
            "analysis-run",
            "analysis-incomplete",
            "reconstruct-start",
            "reconstruct-needed",
            "history-privacy",
            "history-restore",
            "history-copy",
            "history-save",
        ] {
            let text = locale.tr(id);
            assert!(!text.is_empty() && text != id);
        }
        for id in ["mass-trigger", "mass-rule"] {
            let text = locale.tr_args(
                id,
                [
                    ("name", "rule-X".into()),
                    ("count", 101.into()),
                    ("threshold", 100.into()),
                    ("seconds", 30.into()),
                ],
            );
            for expected in ["rule-X", "101", "100", "30"] {
                assert!(text.contains(expected));
            }
        }
        assert_eq!(signature["mass-breakdown"][&None].args.len(), 6);
        assert_eq!(signature["mass-scope"][&None].args.len(), 2);
        assert_eq!(signature["mass-revision"][&None].args.len(), 2);
        assert_eq!(signature["mass-total"][&None].args.len(), 2);
        let prompt = locale.tr("analysis-prompt");
        assert_eq!(prompt.matches("APPROVE").count(), 1);
        let date = locale.date_time(std::time::UNIX_EPOCH);
        assert_eq!(signature["analysis-report"][&None].args.len(), 7);
        for count in ["0", "42"] {
            let report = locale.tr_args(
                "analysis-report",
                [
                    ("incident", "incident-X".into()),
                    ("revision", "revision-Y".into()),
                    ("date", date.clone().into()),
                    ("rejected", "r1".into()),
                    ("accounts", "a2".into()),
                    ("verified", "v3".into()),
                    ("differences", count.into()),
                ],
            );
            for value in [
                "incident-X",
                "revision-Y",
                date.as_str(),
                "r1",
                "a2",
                "v3",
                count,
            ] {
                assert!(report.contains(value));
            }
        }
        assert_ne!(locale.tr("recovery-keep"), locale.tr("recovery-approve"));
        let shortage = locale.tr_args(
            "space-shortfall",
            [
                ("required", "10 GiB".into()),
                ("available", "9 GiB".into()),
                ("missing", "1 GiB".into()),
            ],
        );
        for value in ["10 GiB", "9 GiB", "1 GiB"] {
            assert!(shortage.contains(value));
        }
    }
    let pl = Localizer::new("pl");
    assert_eq!(pl.tr("mass-details"), "Pokaż szczegóły zmian");
    assert_eq!(pl.tr("mass-close"), "Zamknij aplikację");
    assert_eq!(pl.tr("mass-approve"), "Panuję nad sytuacją");
    for (count, noun) in [(1, "plik"), (2, "pliki"), (5, "plików"), (22, "pliki")] {
        let text = pl.tr_args("mass-count", [("count", count.into())]);
        assert_eq!(text, format!("{count} {noun}"));
    }
}
