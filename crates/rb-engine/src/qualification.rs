//! Offline Linear experiment. Neither fixture identities nor priors are support signals.
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Qualification {
    Qualifier,
    Property,
    Vector,
    Joint,
    RejectUncertain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    NotApplicable,
    Supported,
    Uncertain,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Assessment {
    pub qualifier: Support,
    pub property: Support,
    pub vector: Support,
    pub accepted: bool,
    pub inherited: bool,
}

impl Assessment {
    pub(crate) fn denied_path() -> Self {
        Self {
            qualifier: Support::NotApplicable,
            property: Support::NotApplicable,
            vector: Support::NotApplicable,
            accepted: false,
            inherited: true,
        }
    }
}

// Bound bytes before splitting (even a single unbroken token can be huge).
fn normalized(text: &str, bytes: usize) -> String {
    text[..text.floor_char_boundary(bytes)].to_lowercase()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
}

fn stem(word: &str) -> &str {
    let singular = if word.len() > 4 && !word.ends_with("ss") {
        word.strip_suffix('s').unwrap_or(word)
    } else {
        word
    };
    singular
        .strip_suffix("ment")
        .filter(|s| s.len() >= 5)
        .unwrap_or(singular)
}

pub(crate) fn terms(text: &str) -> impl Iterator<Item = &str> {
    words(text)
        .filter(|w| {
            !matches!(
                *w,
                "a" | "an"
                    | "the"
                    | "and"
                    | "or"
                    | "of"
                    | "our"
                    | "for"
                    | "in"
                    | "to"
                    | "by"
                    | "on"
                    | "at"
                    | "is"
                    | "was"
                    | "are"
                    | "were"
                    | "be"
                    | "did"
                    | "do"
                    | "does"
                    | "what"
                    | "which"
                    | "why"
                    | "where"
                    | "when"
                    | "how"
                    | "compare"
                    | "versus"
                    | "vs"
            )
        })
        .map(stem)
}

/// A differing modifier is a conflict only with evidence of a shared slot.
/// The bare noun alone does not assert a competing value.
fn qualifier(query: &[&str], row: &[&str], witnessed: &[bool]) -> Support {
    use Support::*;
    let mut state = NotApplicable;
    for (i, &term) in query.iter().enumerate() {
        if term.bytes().all(|b| b.is_ascii_digit()) {
            if !row.contains(&term) {
                if row.iter().any(|w| w.bytes().all(|b| b.is_ascii_digit())) {
                    return Unsupported;
                }
                state = Uncertain;
            } else if state == NotApplicable {
                state = Supported;
            }
        } else if witnessed.get(i) == Some(&true) {
            let Some(position) = row.iter().position(|w| *w == query[i + 1]) else {
                continue;
            };
            if !row.contains(&term) {
                if position > 0 && !query.contains(&row[position - 1]) {
                    return Unsupported;
                }
                state = Uncertain;
            } else if state == NotApplicable {
                state = Supported;
            }
        }
    }
    state
}

pub(crate) fn assess(
    query: &str,
    candidates: &[(&str, Option<f32>, bool)],
    arm: Qualification,
) -> Vec<Assessment> {
    use Support::*;
    let query = normalized(query, 512);
    let requested: Vec<_> = terms(&query).take(32).collect();
    let compound = words(&query).any(|w| matches!(w, "and" | "or" | "compare" | "versus" | "vs"));
    // Interrogative noun phrase before a third-person verb, e.g. "which X hosts Y".
    let numeric_lookup = requested
        .iter()
        .any(|term| term.bytes().all(|b| b.is_ascii_digit()));
    let focus =
        if !compound && !numeric_lookup && matches!(words(&query).next(), Some("which" | "what")) {
            words(&query)
                .skip(1)
                .take(6)
                .zip(words(&query).skip(2))
                .find_map(|(noun, verb)| {
                    (verb.len() > 3 && verb.ends_with('s') && !verb.ends_with("ss"))
                        .then(|| stem(noun))
                })
        } else {
            None
        };
    let texts: Vec<_> = candidates
        .iter()
        .map(|(text, _, keyword)| {
            if *keyword {
                normalized(text, 2048)
            } else {
                String::new()
            }
        })
        .collect();
    let rows: Vec<Vec<_>> = texts
        .iter()
        .map(|text| terms(text).take(128).collect())
        .collect();
    let coverage: Vec<_> = rows
        .iter()
        .map(|row| requested.iter().filter(|term| row.contains(term)).count())
        .collect();
    let witnessed: Vec<bool> = requested
        .windows(2)
        .map(|pair| {
            rows.iter()
                .any(|row| row.windows(2).any(|words| words == pair))
        })
        .collect();
    let qualifiers: Vec<_> = rows
        .iter()
        .map(|row| {
            if row.is_empty() || compound {
                NotApplicable
            } else {
                qualifier(&requested, row, &witnessed)
            }
        })
        .collect();
    let best = coverage
        .iter()
        .zip(&qualifiers)
        .filter_map(|(&count, &q)| (q != Unsupported).then_some(count))
        .max()
        .unwrap_or(0);
    candidates
        .iter()
        .enumerate()
        .map(|(i, &(_, similarity, keyword))| {
            let row = &rows[i];
            let qualifier = qualifiers[i];
            let property = if !keyword {
                NotApplicable
            } else if requested.is_empty() || coverage[i] == 0 {
                Uncertain
            } else if !compound
                && (focus.is_some_and(|f| !row.contains(&f))
                    || (coverage[i] < best
                        && (coverage[i] * 2 <= best
                            || (best == requested.len() && qualifier != Uncertain))))
            {
                Unsupported
            } else if coverage[i] == requested.len() {
                Supported
            } else {
                Uncertain
            };
            // Development-only raw cosine brackets, never the final score or a provider ID.
            let vector = match similarity {
                _ if keyword => NotApplicable,
                None => return Assessment::denied_path(),
                Some(s) if s >= 0.38 => Supported,
                Some(s) if s >= 0.24 => Uncertain,
                Some(_) => Unsupported,
            };
            let accepted = match arm {
                Qualification::Qualifier => qualifier != Unsupported,
                Qualification::Property => property != Unsupported,
                Qualification::Vector => vector != Unsupported,
                Qualification::Joint | Qualification::RejectUncertain => {
                    [qualifier, property, vector].into_iter().all(|s| {
                        s != Unsupported && (s != Uncertain || arm == Qualification::Joint)
                    })
                }
            };
            Assessment {
                qualifier,
                property,
                vector,
                accepted,
                inherited: false,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omission_is_not_an_opposing_value_and_comparisons_keep_both() {
        let rows = [
            ("Lake server port 9", None, true),
            ("Hill server port 8", None, true),
            ("server port 7", None, true),
        ];
        let answers = assess("Hill server port", &rows, Qualification::Joint);
        assert_eq!(answers[0].qualifier, Support::Unsupported);
        assert_eq!(answers[2].qualifier, Support::Uncertain);
        assert!(answers[1].accepted && answers[2].accepted);
        let compare = assess(
            "Compare Lake and Hill server ports",
            &rows,
            Qualification::Joint,
        );
        assert!(compare[0].accepted && compare[1].accepted);
    }

    #[test]
    fn only_uncertain_treatment_changes_the_vector_borderline() {
        let rows = [
            ("", Some(0.1), false),
            ("", Some(0.3), false),
            ("", Some(0.8), false),
        ];
        for (arm, expected) in [
            (Qualification::Joint, [false, true, true]),
            (Qualification::RejectUncertain, [false, false, true]),
        ] {
            let answers = assess("why", &rows, arm);
            assert_eq!(
                answers.iter().map(|a| a.accepted).collect::<Vec<_>>(),
                expected
            );
        }
    }
}
