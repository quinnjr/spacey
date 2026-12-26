// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The YAML frontmatter of a Test262 test.
//!
//! Every test carries a `/*--- ... ---*/` block describing how to run it
//! (see Test262's `INTERPRETING.md`). Only the small part of YAML those
//! blocks use is read here: top-level `key: value` pairs, flow lists
//! (`[a, b]`), block lists (`- a`), the nested map of `negative`, and folded
//! or literal scalars (`>` and `|`), which are skipped.

/// The phase in which a negative test expects its error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// While parsing the script.
    Parse,
    /// While resolving modules.
    Resolution,
    /// While running the script.
    Runtime,
}

/// What a negative test expects: an error of `error_type` in `phase`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Negative {
    pub phase: Phase,
    pub error_type: String,
}

/// The parts of a test's frontmatter the runner acts on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    /// Harness files to load before the test, beyond `assert.js` and
    /// `sta.js`.
    pub includes: Vec<String>,
    /// The test's flags (`onlyStrict`, `noStrict`, `raw`, `module`,
    /// `async`, ...).
    pub flags: Vec<String>,
    /// The language features the test needs, beyond ES5.1.
    pub features: Vec<String>,
    /// The ES5 section the test was written against, if any.
    pub es5id: Option<String>,
    /// The expected error, for a negative test.
    pub negative: Option<Negative>,
}

impl Metadata {
    /// Whether the test carries `flag`.
    pub fn has_flag(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }
}

/// Why a frontmatter block could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataError {
    /// The source has no `/*--- ... ---*/` block.
    Missing,
    /// `negative` names a phase other than parse, resolution or runtime.
    UnknownPhase(String),
    /// `negative` lacks its phase or type.
    IncompleteNegative,
}

impl std::fmt::Display for MetadataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MetadataError::Missing => f.write_str("no /*--- ---*/ frontmatter"),
            MetadataError::UnknownPhase(p) => write!(f, "unknown negative phase '{p}'"),
            MetadataError::IncompleteNegative => {
                f.write_str("negative needs both a phase and a type")
            }
        }
    }
}

impl std::error::Error for MetadataError {}

/// Reads the frontmatter of the test `source`.
///
/// # Errors
///
/// [`MetadataError::Missing`] when there is no frontmatter block, and the
/// other variants when its `negative` entry is malformed.
pub fn parse(source: &str) -> Result<Metadata, MetadataError> {
    let start = source.find("/*---").ok_or(MetadataError::Missing)? + "/*---".len();
    let len = source[start..]
        .find("---*/")
        .ok_or(MetadataError::Missing)?;
    let block = &source[start..start + len];

    let mut meta = Metadata::default();
    let mut negative_phase = None;
    let mut negative_type = None;
    let mut saw_negative = false;

    // Some tests end their lines with a lone CR, which `lines` keeps.
    let lines: Vec<&str> = block.split(['\n', '\r']).collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.trim().is_empty() || line.starts_with(char::is_whitespace) {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();

        // The indented lines that belong to this key.
        let body_start = i;
        while i < lines.len()
            && (lines[i].trim().is_empty() || lines[i].starts_with(char::is_whitespace))
        {
            i += 1;
        }
        let body = &lines[body_start..i];

        match key {
            "includes" => meta.includes = list(value, body),
            "flags" => meta.flags = list(value, body),
            "features" => meta.features = list(value, body),
            "es5id" => meta.es5id = Some(scalar(value)),
            "negative" => {
                saw_negative = true;
                for entry in body {
                    let Some((k, v)) = entry.trim().split_once(':') else {
                        continue;
                    };
                    match k.trim() {
                        "phase" => negative_phase = Some(scalar(v.trim())),
                        "type" => negative_type = Some(scalar(v.trim())),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    if saw_negative {
        let (Some(phase), Some(error_type)) = (negative_phase, negative_type) else {
            return Err(MetadataError::IncompleteNegative);
        };
        let phase = match phase.as_str() {
            "parse" => Phase::Parse,
            "resolution" => Phase::Resolution,
            "runtime" => Phase::Runtime,
            _ => return Err(MetadataError::UnknownPhase(phase)),
        };
        meta.negative = Some(Negative { phase, error_type });
    }
    Ok(meta)
}

/// A scalar with its quotes and any trailing comment removed.
fn scalar(value: &str) -> String {
    let value = match value.find(" #") {
        Some(at) => &value[..at],
        None => value,
    };
    value
        .trim()
        .trim_matches(|c| c == '\'' || c == '"')
        .to_owned()
}

/// A list written either inline (`[a, b]`, possibly over several lines) or
/// as indented `- item` lines.
fn list(value: &str, body: &[&str]) -> Vec<String> {
    if value.starts_with('[') {
        let mut text = value.to_owned();
        for line in body {
            if text.contains(']') {
                break;
            }
            text.push(' ');
            text.push_str(line.trim());
        }
        let inner = text.trim_start_matches('[');
        let inner = match inner.find(']') {
            Some(end) => &inner[..end],
            None => inner,
        };
        return inner
            .split(',')
            .map(scalar)
            .filter(|item| !item.is_empty())
            .collect();
    }
    body.iter()
        .filter_map(|line| line.trim().strip_prefix('-'))
        .map(|item| scalar(item.trim()))
        .filter(|item| !item.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_flow_lists_and_scalars() {
        let meta = parse(
            "// Copyright\n/*---\nes5id: 15.2.3.3-4-1\ndescription: >\n  \
             a folded: description\n  over lines\nincludes: [propertyHelper.js, \
             compareArray.js]\nflags: [onlyStrict]\nfeatures: [Symbol]\n---*/\ncode();",
        )
        .unwrap();
        assert_eq!(meta.es5id.as_deref(), Some("15.2.3.3-4-1"));
        assert_eq!(meta.includes, ["propertyHelper.js", "compareArray.js"]);
        assert_eq!(meta.flags, ["onlyStrict"]);
        assert_eq!(meta.features, ["Symbol"]);
        assert!(meta.has_flag("onlyStrict"));
        assert!(!meta.has_flag("noStrict"));
        assert_eq!(meta.negative, None);
    }

    #[test]
    fn test_parse_block_lists_and_multiline_flow_lists() {
        let meta =
            parse("/*---\nincludes:\n  - a.js\n  - 'b.js'\nfeatures: [x,\n  y]\nflags: []\n---*/")
                .unwrap();
        assert_eq!(meta.includes, ["a.js", "b.js"]);
        assert_eq!(meta.features, ["x", "y"]);
        assert!(meta.flags.is_empty());
        assert_eq!(meta.es5id, None);
    }

    #[test]
    fn test_parse_negative() {
        let meta = parse(
            "/*---\nnegative:\n  phase: parse\n  type: SyntaxError # why\nflags: [raw]\n---*/",
        )
        .unwrap();
        assert_eq!(
            meta.negative,
            Some(Negative {
                phase: Phase::Parse,
                error_type: "SyntaxError".to_owned()
            })
        );
        assert!(meta.has_flag("raw"));

        let runtime = parse("/*---\nnegative:\n  type: Test262Error\n  phase: runtime\n---*/");
        assert_eq!(runtime.unwrap().negative.unwrap().phase, Phase::Runtime);
        let resolution = parse("/*---\nnegative:\n  phase: resolution\n  type: E\n---*/");
        assert_eq!(
            resolution.unwrap().negative.unwrap().phase,
            Phase::Resolution
        );
    }

    #[test]
    fn test_parse_missing_frontmatter_is_an_error() {
        assert_eq!(parse("code();"), Err(MetadataError::Missing));
        assert_eq!(parse("/*--- never closed"), Err(MetadataError::Missing));
    }

    #[test]
    fn test_parse_malformed_negative_is_an_error() {
        assert_eq!(
            parse("/*---\nnegative:\n  phase: early\n  type: SyntaxError\n---*/"),
            Err(MetadataError::UnknownPhase("early".to_owned()))
        );
        assert_eq!(
            parse("/*---\nnegative:\n  phase: parse\n---*/"),
            Err(MetadataError::IncompleteNegative)
        );
    }

    #[test]
    fn test_metadata_error_display() {
        assert_eq!(
            MetadataError::Missing.to_string(),
            "no /*--- ---*/ frontmatter"
        );
        assert_eq!(
            MetadataError::UnknownPhase("x".into()).to_string(),
            "unknown negative phase 'x'"
        );
        assert_eq!(
            MetadataError::IncompleteNegative.to_string(),
            "negative needs both a phase and a type"
        );
    }
}
