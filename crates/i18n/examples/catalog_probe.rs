//! Offline loader probe compiled only for tests.
use revolution_drive_i18n::{Localizer, available_languages};

fn main() {
    println!(
        "{}",
        available_languages()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    let locale = Localizer::from_system();
    println!("{}", locale.language());
    println!("{}", locale.tr("desktop-comment"));
}
