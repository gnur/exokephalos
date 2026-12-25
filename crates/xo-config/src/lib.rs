//! Versioned, source-preserving local configuration migrations.
//!
//! Runtime parsing and on-disk migration are intentionally separate. Every
//! previously supported schema must have a migration rule or a manual blocker.

pub mod syncd;

use std::collections::BTreeMap;
use std::ops::Range;

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

pub const NATIVE_SCHEMA: u16 = 5;
pub const NATIVE_READ_SCHEMAS: &[u16] = &[4, 5];
// Never remove historical versions when a runtime reader drops compatibility.
pub const NATIVE_SCHEMA_HISTORY: &[u16] = &[4, 5];
pub const SYNCD_SCHEMA: u16 = 1;
pub const SYNCD_SCHEMA_HISTORY: &[u16] = &[1];
pub const UPDATE_PROTOCOL: u16 = 1;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Native,
    Syncd,
}

impl Kind {
    #[must_use]
    pub const fn current(self) -> u16 {
        match self {
            Self::Native => NATIVE_SCHEMA,
            Self::Syncd => SYNCD_SCHEMA,
        }
    }

    const fn constructor(self) -> &'static str {
        match self {
            Self::Native => "xo-config",
            Self::Syncd => "xo-syncd-config",
        }
    }
}

#[derive(Debug)]
pub struct Migration {
    pub from: u16,
    pub to: u16,
    pub document: String,
    pub instructions: &'static str,
}

/// A registry entry is mandatory even when a transition needs human input.
pub struct Rule {
    pub kind: Kind,
    pub from: u16,
    pub to: u16,
    pub manual: Option<ManualStep>,
}

#[derive(Clone, Copy, Serialize)]
pub struct ManualStep {
    pub fields: &'static [&'static str],
    pub required_values: &'static str,
    pub example: &'static str,
    pub validation_command: &'static str,
}

pub const RULES: &[Rule] = &[Rule {
    kind: Kind::Native,
    from: 4,
    to: 5,
    manual: None,
}];

/// Upgrade a literal local config without regenerating or evaluating user code.
/// Unknown or non-literal forms are deliberately manual-action blockers.
pub fn migrate(kind: Kind, source: &str) -> Result<Migration> {
    migrate_with_rules(kind, source, kind.current(), RULES)
}

fn migrate_with_rules(kind: Kind, source: &str, current: u16, rules: &[Rule]) -> Result<Migration> {
    ensure!(source.len() <= 64 * 1024, "configuration exceeds 64 KiB");
    let fields = fields(kind, source).context(
        "Manual configuration required: use a single literal configuration form; preserve your original file and validate the edited file with the target release",
    )?;
    let range = fields
        .get("schema")
        .context("configuration is missing (schema N)")?;
    let from: u16 = source[range.clone()].parse().context(
        "Manual configuration required: replace the schema expression with its literal unsigned version number",
    )?;
    ensure!(
        from <= current,
        "configuration schema {from} is newer than supported schema {current}; do not downgrade"
    );
    let mut version = from;
    while version != current {
        let Some(rule) = rules
            .iter()
            .find(|rule| rule.kind == kind && rule.from == version)
        else {
            bail!(
                "Manual configuration required: schema {version} has no automatic path to {current}. Back up this file; use `{0} config-init` from the target release as a reference and transfer your state/projection paths, server and authentication settings into a separate candidate file. Example: (schema {current}) with (state-dir \"YOUR_EXISTING_STATE_PATH\") and your existing deployment settings. Validate that candidate with `{0} config-check --config CANDIDATE_PATH` before replacing the original. Do not just change the schema number",
                if kind == Kind::Native {
                    "xo"
                } else {
                    "xo-syncd"
                }
            );
        };
        if let Some(step) = &rule.manual {
            bail!(
                "Manual configuration required for fields {}: {}\nExample: {}\nValidate with: {}",
                step.fields.join(", "),
                step.required_values,
                step.example,
                step.validation_command
            );
        }
        ensure!(
            rule.to > version && rule.to <= current,
            "invalid migration registry"
        );
        // The only initial automatic step is 4→5: existing runtime semantics
        // already default a missing server to localhost. Future nontrivial
        // transitions must implement an explicit transform here, not just add
        // a registry entry and blindly bump a version.
        ensure!(
            kind == Kind::Native && version == 4 && rule.to == 5,
            "migration transform is not implemented"
        );
        version = rule.to;
    }
    let mut document = source.to_owned();
    if from != version {
        document.replace_range(range.clone(), &version.to_string());
    }
    Ok(Migration {
        from,
        to: version,
        document,
        instructions: if from == 4 {
            "Native schema 4→5: preserve all values and comments; an omitted server retains the existing http://127.0.0.1:9464 default. Set (server \"https://YOUR-SERVER\") if you use a remote server."
        } else {
            "Configuration already uses the current schema."
        },
    })
}

/// Parse field boundaries rather than rewriting text with regular expressions.
fn fields(kind: Kind, source: &str) -> Result<BTreeMap<String, Range<usize>>> {
    let mut parser = Scanner { source, at: 0 };
    parser.character(b'(')?;
    ensure!(
        parser.atom()? == kind.constructor(),
        "unexpected configuration constructor"
    );
    let mut result = BTreeMap::new();
    loop {
        parser.ignored();
        if parser.peek() == Some(b')') {
            parser.at += 1;
            break;
        }
        parser.character(b'(')?;
        let key = parser.atom()?.to_owned();
        parser.ignored();
        let start = parser.at;
        if parser.peek() == Some(b'"') {
            parser.string()?;
        } else {
            parser.atom()?;
        }
        let end = parser.at;
        parser.character(b')')?;
        ensure!(
            result.insert(key, start..end).is_none(),
            "duplicate configuration field"
        );
    }
    parser.ignored();
    ensure!(
        parser.at == source.len(),
        "unexpected trailing configuration forms"
    );
    Ok(result)
}

struct Scanner<'a> {
    source: &'a str,
    at: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.source.as_bytes().get(self.at).copied()
    }

    fn ignored(&mut self) {
        loop {
            while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
                self.at += 1;
            }
            if self.peek() != Some(b';') {
                break;
            }
            while self.peek().is_some_and(|byte| byte != b'\n') {
                self.at += 1;
            }
        }
    }

    fn character(&mut self, byte: u8) -> Result<()> {
        self.ignored();
        ensure!(
            self.peek() == Some(byte),
            "expected {} at byte {}",
            char::from(byte),
            self.at
        );
        self.at += 1;
        Ok(())
    }

    fn atom(&mut self) -> Result<&str> {
        self.ignored();
        let start = self.at;
        while self
            .peek()
            .is_some_and(|byte| !byte.is_ascii_whitespace() && !b"();\"".contains(&byte))
        {
            self.at += 1;
        }
        ensure!(
            self.at > start,
            "expected a literal value at byte {}",
            self.at
        );
        Ok(&self.source[start..self.at])
    }

    fn string(&mut self) -> Result<()> {
        let start = self.at;
        self.at += 1;
        let mut escaped = false;
        while let Some(byte) = self.peek() {
            self.at += 1;
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                serde_json::from_str::<String>(&self.source[start..self.at])?;
                return Ok(());
            }
        }
        bail!("unterminated string")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_preserves_source_and_is_idempotent() -> Result<()> {
        let source = "; (schema 123)\n(xo-config ; comment\n (schema ; version\n 4)\n (state-dir \"~/münchen\") (server \"a(schema 4)\\\"b\") (projection \"~/notes\"))\n";
        let migrated = migrate(Kind::Native, source)?;
        assert_eq!(migrated.from, 4);
        assert_eq!(migrated.document, source.replacen("\n 4)", "\n 5)", 1));
        assert_eq!(
            migrate(Kind::Native, &migrated.document)?.document,
            migrated.document
        );
        Ok(())
    }

    #[test]
    fn every_supported_historical_schema_has_an_explicit_path() -> Result<()> {
        for (kind, history) in [
            (Kind::Native, NATIVE_SCHEMA_HISTORY),
            (Kind::Syncd, SYNCD_SCHEMA_HISTORY),
        ] {
            assert_eq!(history.last(), Some(&kind.current()));
            for &schema in history {
                let mut version = schema;
                while version != kind.current() {
                    let rules = RULES
                        .iter()
                        .filter(|rule| rule.kind == kind && rule.from == version)
                        .collect::<Vec<_>>();
                    assert_eq!(
                        rules.len(),
                        1,
                        "every historical schema needs a unique migration/manual-action step"
                    );
                    let rule = rules[0];
                    assert!(rule.to > version && history.contains(&rule.to));
                    if let Some(step) = &rule.manual {
                        assert!(
                            !step.fields.is_empty()
                                && !step.required_values.is_empty()
                                && !step.example.is_empty()
                                && step.validation_command.contains("config-check")
                        );
                    }
                    version = rule.to;
                }
            }
        }
        for schema in NATIVE_READ_SCHEMAS {
            assert!(NATIVE_SCHEMA_HISTORY.contains(schema));
        }
        assert_eq!(
            migrate(Kind::Syncd, "(xo-syncd-config (schema 1))")?.to,
            SYNCD_SCHEMA
        );
        Ok(())
    }

    #[test]
    fn historical_fixtures_keep_complete_upgrade_coverage() -> Result<()> {
        let fixtures = [
            (
                Kind::Native,
                4,
                include_str!("../tests/fixtures/native-v4.scm"),
            ),
            (
                Kind::Native,
                5,
                include_str!("../tests/fixtures/native-v5.scm"),
            ),
            (
                Kind::Syncd,
                1,
                include_str!("../tests/fixtures/syncd-v1.scm"),
            ),
        ];
        for (kind, history) in [
            (Kind::Native, NATIVE_SCHEMA_HISTORY),
            (Kind::Syncd, SYNCD_SCHEMA_HISTORY),
        ] {
            assert_eq!(
                history,
                fixtures
                    .iter()
                    .filter(|(fixture_kind, _, _)| *fixture_kind == kind)
                    .map(|(_, version, _)| *version)
                    .collect::<Vec<_>>()
            );
        }
        for (kind, version, source) in fixtures {
            let migration = migrate(kind, source)?;
            assert_eq!(migration.from, version);
            assert_eq!(migration.to, kind.current());
            assert_eq!(
                migrate(kind, &migration.document)?.document,
                migration.document
            );
            assert!(migration.document.starts_with(';'));
        }
        Ok(())
    }

    #[test]
    fn a_future_manual_step_explains_inputs_and_blocks_a_skipped_release() {
        let manual = Rule {
            kind: Kind::Native,
            from: 5,
            to: 6,
            manual: Some(ManualStep {
                fields: &["server"],
                required_values: "Set the HTTPS origin of your deployment; it cannot be inferred.",
                example: "(server \"https://YOUR-SERVER\")",
                validation_command: "xo config-check --config CANDIDATE_PATH",
            }),
        };
        let rules = [
            Rule {
                kind: Kind::Native,
                from: 4,
                to: 5,
                manual: None,
            },
            manual,
        ];
        let error = migrate_with_rules(Kind::Native, "(xo-config (schema 4))", 6, &rules)
            .unwrap_err()
            .to_string();
        for expected in [
            "Manual configuration required",
            "server",
            "https://YOUR-SERVER",
            "config-check",
        ] {
            assert!(error.contains(expected));
        }
    }

    #[test]
    fn unsafe_or_unknown_inputs_are_not_rewritten() {
        for source in [
            "(xo-config (schema 3))",
            "(xo-config (schema 99))",
            "(xo-config (schema (+ 3 1)))",
            "(xo-config (schema 4) (schema 4))",
            "(xo-config (schema 4)) (something-else)",
            "(xo-config (schema 4) (server (read-file \"secret\")))",
        ] {
            assert!(migrate(Kind::Native, source).is_err(), "{source}");
        }
    }
}
