use crate::hotwords::{normalize_word, parse_hotwords};

/// Короткий защищённый термин строго внутри длинной замены (например, «мердж»
/// внутри «мердж реквест => Merge Request») её не блокирует; частичное или
/// равнодлинное перекрытие по-прежнему запрещает замену.
pub(crate) fn has_protected_conflict(spans: &[(usize, usize)], start: usize, end: usize) -> bool {
    spans.iter().any(|&(ps, pe)| {
        ps < end && start < pe && (ps < start || pe > end || (ps == start && pe == end))
    })
}

/// Пост-обработка готового текста: пара «услышано => термин» должна работать
/// и без CTC, и на Whisper, где акустического словаря нет. Замены идут только
/// по явно заданным парам и не задевают сами термины.
pub struct Dictionary {
    aliases: Vec<Alias>,
    protected: Vec<Vec<String>>,
}

struct Alias {
    words: Vec<String>,
    target: String,
}

impl Dictionary {
    pub fn new(raw: &[String]) -> Self {
        let entries = parse_hotwords(raw);
        let mut aliases = Vec::new();
        let mut protected = Vec::new();
        for entry in &entries {
            let term = words_of(&entry.to_display);
            if !term.is_empty() {
                protected.push(term.clone());
            }
            let Some(from) = &entry.from else {
                continue;
            };
            let words: Vec<String> = from.iter().flat_map(|part| words_of(part)).collect();
            // Односимвольные пары давали бы замены на каждом предлоге.
            if words.iter().map(|word| word.chars().count()).sum::<usize>() < 2
                || words.join(" ") == term.join(" ")
            {
                continue;
            }
            aliases.push(Alias {
                words,
                target: entry.to_display.clone(),
            });
        }
        aliases.sort_by(|left, right| {
            right
                .words
                .len()
                .cmp(&left.words.len())
                .then(right.words.join(" ").len().cmp(&left.words.join(" ").len()))
                .then(left.words.join(" ").cmp(&right.words.join(" ")))
        });
        Self { aliases, protected }
    }

    pub fn alias_count(&self) -> usize {
        self.aliases.len()
    }

    pub fn term_count(&self) -> usize {
        self.protected.len()
    }

    pub fn apply(&self, text: &mut String) -> usize {
        if self.aliases.is_empty() {
            return 0;
        }
        let tokens = words_with_spans(text);
        if tokens.is_empty() {
            return 0;
        }
        let protected = self.protected_spans(&tokens);
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        let mut replaced = 0;
        let mut index = 0;
        while index < tokens.len() {
            let Some(alias) = self.aliases.iter().find(|alias| {
                let end = index + alias.words.len();
                end <= tokens.len()
                    && !has_protected_conflict(&protected, index, end)
                    && tokens[index..end]
                        .iter()
                        .zip(&alias.words)
                        .all(|(token, word)| token.word == *word)
                    && (0..alias.words.len() - 1).all(|k| {
                        text[tokens[index + k].end..tokens[index + k + 1].start]
                            .chars()
                            .all(char::is_whitespace)
                    })
            }) else {
                index += 1;
                continue;
            };
            out.push_str(&text[copied..tokens[index].start]);
            out.push_str(&alias.target);
            copied = tokens[index + alias.words.len() - 1].end;
            replaced += alias.words.len();
            index += alias.words.len();
        }
        if replaced == 0 {
            return 0;
        }
        out.push_str(&text[copied..]);
        *text = out;
        replaced
    }

    fn protected_spans(&self, tokens: &[Token]) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        for term in &self.protected {
            if term.is_empty() || term.len() > tokens.len() {
                continue;
            }
            for start in 0..=tokens.len() - term.len() {
                if tokens[start..start + term.len()]
                    .iter()
                    .zip(term)
                    .all(|(token, word)| token.word == *word)
                {
                    spans.push((start, start + term.len()));
                }
            }
        }
        spans
    }
}

struct Token {
    start: usize,
    end: usize,
    word: String,
}

fn words_with_spans(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut offset = 0;
    while offset < text.len() {
        while let Some(character) = text[offset..].chars().next() {
            if character.is_whitespace() {
                offset += character.len_utf8();
            } else {
                break;
            }
        }
        if offset >= text.len() {
            break;
        }
        let start = offset;
        while let Some(character) = text[offset..].chars().next() {
            if character.is_whitespace() {
                break;
            }
            offset += character.len_utf8();
        }
        let raw = &text[start..offset];
        let Some((begin, _)) = raw
            .char_indices()
            .find(|(_, character)| character.is_alphanumeric())
        else {
            continue;
        };
        let Some((last, character)) = raw
            .char_indices()
            .rev()
            .find(|(_, character)| character.is_alphanumeric())
        else {
            continue;
        };
        tokens.push(Token {
            start: start + begin,
            end: start + last + character.len_utf8(),
            word: normalize_word(&raw[begin..last + character.len_utf8()]),
        });
    }
    tokens
}

fn words_of(value: &str) -> Vec<String> {
    words_with_spans(value)
        .into_iter()
        .map(|token| token.word)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionary(raw: &[&str]) -> Dictionary {
        Dictionary::new(
            &raw.iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>(),
        )
    }

    fn corrected(dictionary: &Dictionary, text: &str) -> String {
        let mut text = text.to_string();
        dictionary.apply(&mut text);
        text
    }

    #[test]
    fn applies_aliases_with_boundaries_normalization_and_protection() {
        let cases: &[(&[&str], &str, &str)] = &[
            (
                &["мерши => merge"],
                "Мы обсудили мерши, и всё.",
                "Мы обсудили merge, и всё.",
            ),
            (&["мерши => merge"], "МЕРШИ! мершинг", "merge! мершинг"),
            (
                &["юзер флоу => User Flow"],
                "юзер  флоу, юзер-флоу, юзер, флоу, юзер. флоу",
                "User Flow, юзер-флоу, юзер, флоу, юзер. флоу",
            ),
            (
                &["юзер флоу готов => User Flow Ready"],
                "юзер флоу готов сейчас",
                "User Flow Ready сейчас",
            ),
            (
                &["Сбер Банк", "сбер => Сбербанк"],
                "Сбер Банк и сбер",
                "Сбер Банк и Сбербанк",
            ),
            (
                &["секс-баг => фикс багов"],
                "секс-баг готов",
                "фикс багов готов",
            ),
            (&["ёлка => Ёлочка"], "ЁЛКА стоит", "Ёлочка стоит"),
            (
                &["альфа => бета", "альфарий => гамма"],
                "альфарий альфа",
                "гамма бета",
            ),
            (
                &["мерж => мердж", "мердж реквест => Merge Request"],
                "мерж и мердж реквест",
                "мердж и Merge Request",
            ),
            (
                &["Сбер Банк", "банк реквест => Bank Request"],
                "Сбер Банк реквест",
                "Сбер Банк реквест",
            ),
        ];
        for (rules, input, expected) in cases {
            assert_eq!(
                corrected(&dictionary(rules), input),
                *expected,
                "input={input}"
            );
        }
    }

    #[test]
    fn skips_short_empty_and_identity_aliases() {
        let dictionary = dictionary(&["я => I", "merge => merge", "api => API", " => пусто"]);
        assert_eq!(dictionary.alias_count(), 0);
        assert_eq!(corrected(&dictionary, "я merge api"), "я merge api");
    }
}
