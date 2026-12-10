use std::collections::HashSet;

/// Без зависимости от ONNX: конфиг и HTTP собираются и без моделей.
pub const MAX_HOTWORDS: usize = 500;
pub const MAX_EFFECTIVE_HOTWORDS: usize = 700;
pub const MAX_HOTWORD_CHARS: usize = 64;
pub const DEFAULT_CONFIDENCE_THRESHOLD: f64 = 0.55;

pub fn confidence_threshold() -> f64 {
    static VALUE: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| {
        if std::env::var("MR_HOTWORD_BENCH").as_deref() != Ok("1") {
            return DEFAULT_CONFIDENCE_THRESHOLD;
        }
        std::env::var("MR_HOTWORD_CONFIDENCE")
            .ok()
            .and_then(|raw| parse_confidence(&raw))
            .unwrap_or(DEFAULT_CONFIDENCE_THRESHOLD)
    })
}

fn parse_confidence(raw: &str) -> Option<f64> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
}

pub fn normalize_term(s: &str) -> String {
    s.to_lowercase()
        .replace('ё', "е")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn normalize_word(s: &str) -> String {
    normalize_term(s)
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

fn sanitize_capped(raw: &[String], max_items: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for r in raw {
        let n = normalize_term(r);
        if n.is_empty() || n.chars().count() > MAX_HOTWORD_CHARS {
            continue;
        }
        if seen.insert(n) {
            out.push(r.trim().to_string());
        }
        if out.len() >= max_items {
            break;
        }
    }
    out
}

pub fn sanitize_hotwords(raw: &[String]) -> Vec<String> {
    sanitize_capped(raw, MAX_HOTWORDS)
}

pub fn sanitize_effective_hotwords(raw: &[String]) -> Vec<String> {
    sanitize_capped(raw, MAX_EFFECTIVE_HOTWORDS)
}

pub struct HotwordEntry {
    pub boost: String,
    pub from: Option<Vec<String>>,
    pub to_display: String,
}

pub fn parse_hotwords(raw: &[String]) -> Vec<HotwordEntry> {
    let mut out = Vec::new();
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for r in sanitize_effective_hotwords(raw) {
        if let Some((a, b)) = r.split_once("=>") {
            let from: Vec<String> = normalize_term(a)
                .split(' ')
                .filter(|w| !w.is_empty())
                .map(normalize_word)
                .collect();
            let to_display = b.trim().to_string();
            let boost = normalize_term(b);
            if from.is_empty() || boost.is_empty() {
                continue;
            }
            if from.join(" ") == boost {
                if seen.insert((String::new(), boost.clone())) {
                    out.push(HotwordEntry {
                        boost,
                        from: None,
                        to_display,
                    });
                }
            } else if seen.insert((from.join(" "), boost.clone())) {
                out.push(HotwordEntry {
                    boost,
                    from: Some(from),
                    to_display,
                });
            }
            continue;
        }
        let boost = normalize_term(&r);
        if !boost.is_empty() && seen.insert((String::new(), boost.clone())) {
            out.push(HotwordEntry {
                boost,
                from: None,
                to_display: r,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_caps_and_dedups() {
        let raw = vec![
            "  Сбер  ".to_string(),
            "сбер".to_string(),
            String::new(),
            "x".repeat(65),
            "Гiga".to_string(),
        ];
        assert_eq!(
            sanitize_hotwords(&raw),
            vec!["Сбер".to_string(), "Гiga".to_string()]
        );
        let many: Vec<String> = (0..600).map(|i| format!("слово{i}")).collect();
        assert_eq!(sanitize_hotwords(&many).len(), MAX_HOTWORDS);
        assert_eq!(normalize_term("Ёлка  Палка"), "елка палка");
    }

    #[test]
    fn confidence_override_accepts_only_probabilities() {
        for (raw, expected) in [
            ("0.4", Some(0.4)),
            (" 1 ", Some(1.0)),
            ("1.1", None),
            ("-0.1", None),
            ("нет", None),
        ] {
            assert_eq!(parse_confidence(raw), expected, "raw={raw}");
        }
    }

    #[test]
    fn parse_pairs_and_plain() {
        let raw = vec![
            "Сбер".to_string(),
            "сбир => Сбер".to_string(),
            "юзер флоу => User Flow".to_string(),
            "Сбер => Сбербанк".to_string(),
            "битая => ".to_string(),
            "=> пусто".to_string(),
        ];
        let entries = parse_hotwords(&raw);
        assert_eq!(entries.len(), 4);
        assert!(entries[0].from.is_none());
        assert_eq!(entries[0].boost, "сбер");
        assert_eq!(entries[1].from, Some(vec!["сбир".to_string()]));
        assert_eq!(entries[1].boost, "сбер");
        assert_eq!(entries[1].to_display, "Сбер");
        assert_eq!(
            entries[2].from,
            Some(vec!["юзер".to_string(), "флоу".to_string()])
        );
        assert_eq!(entries[2].to_display, "User Flow");
        assert_eq!(entries[3].from, Some(vec!["сбер".to_string()]));
        assert_eq!(entries[3].boost, "сбербанк");
    }

    #[test]
    fn effective_limit_keeps_presets_beyond_personal_cap() {
        let mut combined: Vec<String> = (0..500).map(|i| format!("личный{i}")).collect();
        combined.extend((0..120).map(|i| format!("пресет{i}")));
        combined.push("личный0".to_string());
        assert_eq!(sanitize_hotwords(&combined).len(), MAX_HOTWORDS);
        let eff = sanitize_effective_hotwords(&combined);
        assert_eq!(eff.len(), 620);
        assert_eq!(parse_hotwords(&combined).len(), 620);
    }
}
