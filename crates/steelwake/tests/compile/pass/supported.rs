use steelwake::{Patch, Schema, Validate};

#[derive(serde::Deserialize, Schema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
struct Settings {
    #[validate(length(min = 1, max = 10))]
    display_name: String,
    #[serde(rename = "n")]
    #[validate(range(min = -5, max = 5))]
    count: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { display_name: String::new(), count: 0, note: None }
    }
}

#[derive(serde::Deserialize, Schema, Validate)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Mode {
    Fast,
    SlowAndSafe,
}

#[derive(serde::Deserialize, Schema, Validate)]
struct ChangeSettings {
    #[serde(default)]
    #[validate(length(min = 1, max = 10))]
    note: Patch<String>,
}

fn main() {
    let _ = ChangeSettings { note: Patch::Absent };
    let _ = Settings::default();
    let _ = Mode::Fast;
    let _ = Mode::SlowAndSafe;
}
