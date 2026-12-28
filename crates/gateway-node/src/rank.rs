//! Pure ranking pipeline for the gateway.

use crate::config::PluginConfig;
use crate::plugin::PluginResult;
use common::FederationResult;

/// A plugin's contribution after execution, ready for ranking.
pub struct PluginOutput {
    pub rank_weight: f64,
    pub language_bias: Vec<String>,
    pub max_results: usize,
    pub results: Vec<PluginResult>,
}

impl PluginOutput {
    pub fn from_config(plugin: &PluginConfig, results: Vec<PluginResult>) -> Self {
        Self {
            rank_weight: plugin.rank_weight,
            language_bias: plugin.language_bias.clone(),
            max_results: plugin.max_results,
            results,
        }
    }
}

#[derive(Debug, Clone)]
struct Scored {
    result: PluginResult,
    score: f64,
    order: usize,
}

/// Merge, score, sort and cap plugin results, assigning ranks 1..N.
pub fn rank(plugins: &[PluginOutput]) -> Vec<FederationResult> {
    let mut scored: Vec<Scored> = Vec::new();
    let mut order = 0usize;
    for plugin in plugins {
        for (index, result) in plugin.results.iter().take(plugin.max_results).enumerate() {
            let local_rank = (index + 1) as f64;
            let mut score = plugin.rank_weight * (1.0 / local_rank);
            let detected = result
                .language
                .as_deref()
                .or_else(|| detect_language(&format!("{} {}", result.title, result.snippet)));
            if !plugin.language_bias.is_empty()
                && let Some(lang) = detected
                && !plugin.language_bias.iter().any(|b| b == lang)
            {
                score *= 0.5;
            }
            scored.push(Scored {
                result: result.clone(),
                score,
                order,
            });
            order += 1;
        }
    }
    // Stable sort by score descending; ties keep merge order.
    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.order.cmp(&b.order))
    });
    scored
        .into_iter()
        .take(100)
        .enumerate()
        .map(|(i, s)| FederationResult {
            title: s.result.title,
            url: s.result.url,
            snippet: s.result.snippet,
            rank: (i + 1) as u32,
        })
        .collect()
}

/// Detect a language from title+snippet text only. Returns `None` when unsure.
pub fn detect_language(text: &str) -> Option<&'static str> {
    // Script ranges first.
    let mut has_cyrillic = false;
    let mut has_hangul = false;
    let mut has_hiragana = false;
    let mut has_katakana = false;
    let mut has_cjk = false;
    let mut has_umlaut = false;
    for ch in text.chars() {
        let cp = ch as u32;
        if (0x0400..=0x04FF).contains(&cp) || (0x0500..=0x052F).contains(&cp) {
            has_cyrillic = true;
        } else if (0xAC00..=0xD7AF).contains(&cp) || (0x1100..=0x11FF).contains(&cp) {
            has_hangul = true;
        } else if (0x3040..=0x309F).contains(&cp) {
            has_hiragana = true;
        } else if (0x30A0..=0x30FF).contains(&cp) {
            has_katakana = true;
        } else if (0x4E00..=0x9FFF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0x20000..=0x2A6DF).contains(&cp)
        {
            has_cjk = true;
        }
        if matches!(ch, 'ä' | 'ö' | 'ü' | 'Ä' | 'Ö' | 'Ü' | 'ß') {
            has_umlaut = true;
        }
    }
    if has_cyrillic {
        return Some("ru");
    }
    if has_hangul {
        return Some("ko");
    }
    if has_hiragana || has_katakana {
        return Some("ja");
    }
    if has_cjk {
        return Some("zh");
    }
    if has_umlaut {
        return Some("de");
    }

    // Latin-script word heuristics.
    let lower = text.to_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let de_words = [
        "der", "die", "das", "und", "ist", "nicht", "ein", "eine", "mit", "für", "auf", "von",
        "zu", "den", "dem", "des",
    ];
    let en_words = [
        "the", "and", "is", "of", "to", "in", "for", "on", "with", "that", "this", "a", "an", "as",
        "it", "are", "was", "be",
    ];
    let mut de_score = 0i32;
    let mut en_score = 0i32;
    for token in &tokens {
        if de_words.contains(token) {
            de_score += 1;
        }
        if en_words.contains(token) {
            en_score += 1;
        }
    }
    if de_score > en_score && de_score > 0 {
        return Some("de");
    }
    if en_score > de_score && en_score > 0 {
        return Some("en");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_language_scripts() {
        assert_eq!(detect_language("Привет мир"), Some("ru"));
        assert_eq!(detect_language("こんにちは世界"), Some("ja"));
        assert_eq!(detect_language("你好世界"), Some("zh"));
        assert_eq!(detect_language("안녕하세요"), Some("ko"));
        assert_eq!(detect_language("Über die Brücke"), Some("de"));
    }

    #[test]
    fn detect_language_words() {
        assert_eq!(
            detect_language("the quick brown fox jumps over the lazy dog"),
            Some("en")
        );
        assert_eq!(
            detect_language("der schnelle braune fuchs springt über die faule hund"),
            Some("de")
        );
    }

    #[test]
    fn detect_language_unsure() {
        assert_eq!(detect_language("xyzzy plugh"), None);
        assert_eq!(detect_language(""), None);
    }

    #[test]
    fn ranker_preserves_plugin_order_and_weight() {
        let plugins = vec![
            PluginOutput {
                rank_weight: 2.0,
                language_bias: vec![],
                max_results: 10,
                results: vec![
                    PluginResult {
                        title: "a1".into(),
                        url: "u1".into(),
                        snippet: "s".into(),
                        language: None,
                    },
                    PluginResult {
                        title: "a2".into(),
                        url: "u2".into(),
                        snippet: "s".into(),
                        language: None,
                    },
                ],
            },
            PluginOutput {
                rank_weight: 1.0,
                language_bias: vec![],
                max_results: 10,
                results: vec![PluginResult {
                    title: "b1".into(),
                    url: "u3".into(),
                    snippet: "s".into(),
                    language: None,
                }],
            },
        ];
        let out = rank(&plugins);
        // a's first result has score 2.0, b's 1.0, a's second 1.0; tie between b1 and a2 keeps merge order: a2 before b1? Merge order: a1(0), a2(1), b1(2). Stable sort desc: a1(2.0), then a2(1.0) before b1(1.0) because order index lower.
        assert_eq!(out[0].title, "a1");
        assert_eq!(out[1].title, "a2");
        assert_eq!(out[2].title, "b1");
        assert_eq!(out[0].rank, 1);
    }

    #[test]
    fn language_penalty_applies() {
        let plugins = vec![
            PluginOutput {
                rank_weight: 1.0,
                language_bias: vec!["en".into()],
                max_results: 10,
                results: vec![PluginResult {
                    title: "German thing".into(),
                    url: "u1".into(),
                    snippet: "Über die".into(),
                    language: None,
                }],
            },
            PluginOutput {
                rank_weight: 1.0,
                language_bias: vec!["en".into()],
                max_results: 10,
                results: vec![PluginResult {
                    title: "English thing".into(),
                    url: "u2".into(),
                    snippet: "the thing".into(),
                    language: None,
                }],
            },
        ];
        let out = rank(&plugins);
        // English (no penalty) should outrank German (penalty), despite equal base scores.
        assert_eq!(out[0].title, "English thing");
        assert_eq!(out[1].title, "German thing");
    }

    #[test]
    fn cap_at_100() {
        let mut results = Vec::new();
        for i in 0..150 {
            results.push(PluginResult {
                title: format!("t{i}"),
                url: format!("u{i}"),
                snippet: "s".into(),
                language: None,
            });
        }
        let plugins = vec![PluginOutput {
            rank_weight: 1.0,
            language_bias: vec![],
            max_results: 200,
            results,
        }];
        let out = rank(&plugins);
        assert_eq!(out.len(), 100);
        assert_eq!(out[99].rank, 100);
    }

    #[test]
    fn max_results_per_plugin() {
        let results = vec![
            PluginResult {
                title: "a".into(),
                url: "u".into(),
                snippet: "s".into(),
                language: None,
            },
            PluginResult {
                title: "b".into(),
                url: "u".into(),
                snippet: "s".into(),
                language: None,
            },
        ];
        let plugins = vec![PluginOutput {
            rank_weight: 1.0,
            language_bias: vec![],
            max_results: 1,
            results,
        }];
        let out = rank(&plugins);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title, "a");
    }
}
