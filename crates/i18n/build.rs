use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    // The loader embeds individual files, but a new directory also needs to
    // trigger macro expansion on incremental builds.
    println!("cargo::rerun-if-changed=locales");
    let mut tags = BTreeSet::new();
    let mut checks = BTreeSet::new();
    for entry in fs::read_dir("locales").expect("read production locales") {
        let entry = entry.expect("read locale directory");
        let tag = entry.file_name().into_string().expect("UTF-8 language tag");
        assert!(
            entry.file_type().unwrap().is_dir() && entry.path().join("main.ftl").is_file(),
            "expected locales/{tag}/main.ftl"
        );
        assert!(
            tags.insert(tag.to_ascii_lowercase().replace('_', "-")),
            "duplicate language tag: {tag}"
        );
        assert!(!tag.contains('_'), "use hyphens in language tag: {tag}");
        // static_loader! silently skips invalid tags. Validate all names with
        // the same language parser at compile time, without a second registry.
        checks.insert(format!("let _ = fluent_templates::langid!({tag:?});\n"));
    }
    let checks = format!(
        "const _: fn() = || {{\n{}}};\n",
        checks.into_iter().collect::<String>()
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("check_tags.rs"), checks).expect("write catalog checks");
}
