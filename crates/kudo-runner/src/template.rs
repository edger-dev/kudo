//! Strict `{{key}}` template extraction and interpolation with `\{{` escape.
//!
//! implements: 92ae7831a2121f91ba742bd21be4b4e7050440c2ec6dbbda44dcb2329dfcd129@92ae7831a2121f91ba742bd21be4b4e7050440c2ec6dbbda44dcb2329dfcd129

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Runner-injected keys that do not have to be provided in the item JSON.
pub const BUILTIN_KEYS: &[&str] = &[
    "item_id",
    "attempt",
    "worktree",
    "branch",
    "prev_error",
    "reply_file",
];

/// Errors from template parsing or rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateError {
    UnclosedPlaceholder { offset: usize },
    EmptyPlaceholder { offset: usize },
    MissingKey { key: String },
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnclosedPlaceholder { offset } => {
                write!(f, "unclosed `{{{{` placeholder at byte {offset}")
            }
            Self::EmptyPlaceholder { offset } => {
                write!(f, "empty `{{{{}}}}` placeholder at byte {offset}")
            }
            Self::MissingKey { key } => {
                write!(f, "missing template variable `{key}`")
            }
        }
    }
}

impl std::error::Error for TemplateError {}

/// Extract all distinct placeholder keys referenced by `template`.
pub fn extract_keys(template: &str) -> Result<BTreeSet<String>, TemplateError> {
    let mut keys = BTreeSet::new();
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 2 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'{' && bytes[i + 2] == b'{'
        {
            i += 3;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            let start = i;
            let rest = &template[i + 2..];
            let Some(end_rel) = rest.find("}}") else {
                return Err(TemplateError::UnclosedPlaceholder { offset: start });
            };
            let key = rest[..end_rel].trim();
            if key.is_empty() {
                return Err(TemplateError::EmptyPlaceholder { offset: start });
            }
            keys.insert(key.to_owned());
            i = i + 2 + end_rel + 2;
            continue;
        }
        i += 1;
    }
    Ok(keys)
}

/// Render `template` strictly against `vars`. Any unresolved placeholder is an error.
pub fn render(template: &str, vars: &BTreeMap<String, String>) -> Result<String, TemplateError> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    let mut offset = 0;

    while !rest.is_empty() {
        if rest.starts_with("\\{{") {
            out.push_str("{{");
            rest = &rest[3..];
            offset += 3;
            continue;
        }
        if rest.starts_with("{{") {
            let after_open = &rest[2..];
            let Some(end_rel) = after_open.find("}}") else {
                return Err(TemplateError::UnclosedPlaceholder { offset });
            };
            let key = after_open[..end_rel].trim();
            if key.is_empty() {
                return Err(TemplateError::EmptyPlaceholder { offset });
            }
            let Some(value) = vars.get(key) else {
                return Err(TemplateError::MissingKey {
                    key: key.to_owned(),
                });
            };
            out.push_str(value);
            let advance = 2 + end_rel + 2;
            rest = &rest[advance..];
            offset += advance;
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        let len = ch.len_utf8();
        rest = &rest[len..];
        offset += len;
    }

    Ok(out)
}

/// Render every argument in an `argv` slice strictly against `vars`.
pub fn render_argv(
    argv: &[String],
    vars: &BTreeMap<String, String>,
) -> Result<Vec<String>, TemplateError> {
    argv.iter().map(|arg| render(arg, vars)).collect()
}

/// Whether `key` is a built-in runner-supplied variable.
pub fn is_builtin(key: &str) -> bool {
    BUILTIN_KEYS.contains(&key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_known_keys_and_escaped_braces() -> Result<(), TemplateError> {
        let mut vars = BTreeMap::new();
        vars.insert("title".into(), "白桦林".into());
        vars.insert("artist".into(), "朴树".into());
        let out = render("Song {{title}} by {{ artist }} literal \\{{keep}}", &vars)?;
        assert_eq!(out, "Song 白桦林 by 朴树 literal {{keep}}");
        Ok(())
    }

    #[test]
    fn rejects_missing_key() {
        let vars = BTreeMap::new();
        let err = render("Convert {{title}}", &vars);
        assert_eq!(
            err,
            Err(TemplateError::MissingKey {
                key: "title".into()
            })
        );
    }

    #[test]
    fn rejects_unclosed_and_empty_placeholders() {
        assert_eq!(
            extract_keys("hello {{title"),
            Err(TemplateError::UnclosedPlaceholder { offset: 6 })
        );
        assert_eq!(
            extract_keys("hello {{  }}"),
            Err(TemplateError::EmptyPlaceholder { offset: 6 })
        );
    }

    #[test]
    fn extracts_distinct_non_escaped_keys() -> Result<(), TemplateError> {
        let keys = extract_keys("{{a}} \\{{ignored}} {{b}} {{a}}")?;
        let expected: BTreeSet<String> = ["a".into(), "b".into()].into_iter().collect();
        assert_eq!(keys, expected);
        Ok(())
    }
}
