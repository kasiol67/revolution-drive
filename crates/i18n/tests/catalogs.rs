use fluent_syntax::{ast::Entry, parser};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

type Signature = BTreeMap<String, (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>)>;

fn inspect(text: &str) -> Result<Signature, String> {
    let parsed = parser::parse(text)
        .map_err(|(_, errors)| format!("line {}", text[..errors[0].pos.start].lines().count()))?;
    let mut ids = Signature::new();
    for entry in parsed.body {
        if let Entry::Message(msg) = entry {
            let id = msg.id.name.to_string();
            let attrs: BTreeSet<_> = msg
                .attributes
                .iter()
                .map(|a| a.id.name.to_owned())
                .collect();
            if ids
                .insert(id.clone(), (attrs, BTreeSet::new(), BTreeSet::new()))
                .is_some()
            {
                return Err(id);
            }
        }
    }
    let mut id = "";
    for line in text.lines() {
        if line.starts_with('#') {
            continue;
        }
        if !line.starts_with(char::is_whitespace)
            && let Some((name, _)) = line.split_once('=')
        {
            id = name.trim();
        }
        for text in line.split('$').skip(1) {
            let arg: String = text
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if !arg.is_empty() {
                ids.get_mut(id).ok_or(id)?.1.insert(arg);
            }
        }
        for exp in line.split('{').skip(1) {
            let reference = exp.trim_start().split([' ', '}']).next().unwrap_or("");
            if reference.starts_with(|c: char| c.is_ascii_lowercase()) {
                let (name, attr) = reference
                    .split_once('.')
                    .map_or((reference, None), |(n, a)| (n, Some(a)));
                let target = ids.get(name).ok_or(id)?;
                if attr.is_some_and(|a| !target.0.contains(a)) {
                    return Err(id.to_owned());
                }
                ids.get_mut(id).ok_or(id)?.2.insert(reference.to_owned());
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
    let reference = inspect(include_str!("../locales/en-US/main.ftl")).unwrap();
    let mut tags = BTreeSet::new();
    for entry in fs::read_dir("locales").unwrap() {
        let path = entry.unwrap().path();
        let tag = path.file_name().unwrap().to_str().unwrap();
        check(
            tag,
            &fs::read_to_string(path.join("main.ftl")).unwrap(),
            &reference,
        )
        .unwrap();
        tags.insert(tag.to_string());
    }
    for tag in ["en-US", "pl", "es", "pt-BR"] {
        assert!(tags.contains(tag))
    }
    let good = "item = { $name }\n    .label = Item\nnext = { item }\n";
    let signature = inspect(good).unwrap();
    for bad in [
        format!("{good}bad = {{"),
        format!("{good}item = Again"),
        format!("{good}extra = Added"),
        good.replace("next = { item }\n", ""),
        good.replace("{ item }", "{ unknown }"),
        good.replace("{ item }", "{ item.missing }"),
        good.replace("{ item }", "{ item.label }"),
        good.replace("$name", "$other"),
        good.replace(".label", ".value"),
    ] {
        let error = check("zz", &bad, &signature).unwrap_err();
        assert!(error.starts_with("zz/main.ftl "));
    }
}
