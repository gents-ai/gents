//! Fixed Google AI Ultra model catalog and per-model thinking-level clamping.
//!
//! External premise: the Google AI Ultra plan endpoint has no model-list
//! endpoint; its five models and supported `thinking_level` values are fixed
//! by Google's partner specification and thinking guide (Neon/Hydrogen
//! `low..xhigh`, Carbon `low..high`, Flash-Lite `minimal..high`, Helium
//! `minimal..xhigh`; 1M context, 64K max output).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoogleAiUltraModel {
    pub id: &'static str,
    pub display_name: &'static str,
    pub context_window: i64,
    pub max_output_tokens: i64,
    pub thinking_levels: &'static [&'static str],
}

const GEMINI_4_XHIGH: &[&str] = &["low", "medium", "high", "xhigh"];
const GEMINI_4: &[&str] = &["low", "medium", "high"];
const FLASH_LITE: &[&str] = &["minimal", "low", "medium", "high"];
const HELIUM: &[&str] = &["minimal", "low", "medium", "high", "xhigh"];

pub const GOOGLE_AI_ULTRA_MODELS: &[GoogleAiUltraModel] = &[
    GoogleAiUltraModel {
        id: "gemini-4-hydrogen",
        display_name: "Gemini 4 Hydrogen",
        context_window: 1_048_576,
        max_output_tokens: 65_536,
        thinking_levels: GEMINI_4_XHIGH,
    },
    GoogleAiUltraModel {
        id: "gemini-4-neon",
        display_name: "Gemini 4 Neon",
        context_window: 1_048_576,
        max_output_tokens: 65_536,
        thinking_levels: GEMINI_4_XHIGH,
    },
    GoogleAiUltraModel {
        id: "gemini-4-carbon",
        display_name: "Gemini 4 Carbon",
        context_window: 1_048_576,
        max_output_tokens: 65_536,
        thinking_levels: GEMINI_4,
    },
    GoogleAiUltraModel {
        id: "gemini-3.5-flash-lite",
        display_name: "Gemini 3.5 Flash-Lite",
        context_window: 1_048_576,
        max_output_tokens: 65_536,
        thinking_levels: FLASH_LITE,
    },
    GoogleAiUltraModel {
        id: "gemini-helium",
        display_name: "Gemini Helium",
        context_window: 1_048_576,
        max_output_tokens: 65_536,
        thinking_levels: HELIUM,
    },
];

pub fn default_model_name() -> &'static str {
    "gemini-4-hydrogen"
}

pub fn model_spec(model_id: &str) -> Option<&'static GoogleAiUltraModel> {
    GOOGLE_AI_ULTRA_MODELS
        .iter()
        .find(|model| model.id == model_id)
}

/// Clamps a requested Gents reasoning effort (`none`, `minimal`, `low`,
/// `medium`, `high`, `xhigh`, `max`, `ultra`) to the nearest `thinking_level`
/// supported by `model_id`. `"none"` returns `None` (omitted, letting the
/// model default apply; Gemini 4 cannot turn thinking off).
pub fn clamp_thinking_level(model_id: &str, requested: &str) -> Option<&'static str> {
    let levels = model_spec(model_id)
        .map(|spec| spec.thinking_levels)
        .unwrap_or(GEMINI_4_XHIGH);
    let trimmed = requested.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "none" || trimmed == "off" {
        return None;
    }
    let rank = match trimmed.as_str() {
        "minimal" => 0,
        "low" => 1,
        "medium" => 2,
        "high" => 3,
        "xhigh" | "max" | "ultra" => 4,
        _ => return None,
    };
    let level_rank = |level: &str| -> usize {
        match level {
            "minimal" => 0,
            "low" => 1,
            "medium" => 2,
            "high" => 3,
            "xhigh" => 4,
            _ => 2,
        }
    };
    if let Some(&exact) = levels.iter().find(|&&level| level_rank(level) == rank) {
        return Some(exact);
    }
    let first = levels.first().copied()?;
    let last = levels.last().copied()?;
    if rank < level_rank(first) {
        Some(first)
    } else {
        Some(last)
    }
}
