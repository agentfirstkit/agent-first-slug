use std::process::ExitCode;

use agent_first_data::skill::{
    SKILL_CLI_ACTIONS, SkillAsset, SkillCliRequest, SkillSpec, skill_cli_commands,
};
use agent_first_data::{
    ArgSpec, BuiltCliSpec, CliHandler, CliMain, CliSpec, CliSpecError, CliStop, Combination,
    CommandSpec, OutputSpec, ProcessEmitter, ResolvedInvocation, build_afdata_cli,
    cli_invocation_invalid_event, json_error,
};
use agent_first_slug::{
    AllowedCharacterSet, DotHandlingPolicy, EmptyOutputPolicy, SlugConfig, SlugError,
    SlugValidationPolicy, TransliterationPolicy, slugify, validate_slug,
};
use serde_json::json;

const SKILL_SPEC: SkillSpec = SkillSpec {
    name: "agent-first-slug",
    source: include_str!("../../skills/agent-first-slug/SKILL.md"),
    title: "Agent-First Slug",
    marker_slug: "afslug",
    // SKILL.md ships with an OpenAI/Codex agent interface file; it installs
    // alongside SKILL.md as a bundled asset.
    assets: &[SkillAsset {
        path: "agents/openai.yaml",
        contents: include_str!("../../skills/agent-first-slug/agents/openai.yaml"),
    }],
};

fn output() -> OutputSpec {
    OutputSpec::protocol_finite(
        ["json", "yaml", "plain"],
        ["split", "stdout", "stderr"],
        "json",
        "split",
    )
}

/// The whole CLI: one registry that is the single source for argv parsing,
/// typed values, legal argument combinations, help, and `docs/cli.md`.
fn cli_spec() -> Result<BuiltCliSpec, CliSpecError> {
    let mut spec = CliSpec::new("afslug", env!("CARGO_PKG_VERSION"))
        .about("Generate and validate slugs with explicit agent-first-slug rules.")
        .display_name(env!("DISPLAY_NAME"))
        .lifecycle_output(output())
        .command(CommandSpec::root())
        .command(slugify_command())
        .command(validate_command());
    for command in skill_cli_commands(&SKILL_SPEC, &output()) {
        spec = spec.command(command);
    }
    // Absent from a source tarball with no reachable .git, and the version
    // payload omits it rather than reporting the literal "unknown".
    if let Some(build) = Some(env!("GIT_SHA")).filter(|sha| *sha != "unknown") {
        spec = spec.build_id(build);
    }
    build_afdata_cli(spec)
}

fn slugify_command() -> CommandSpec {
    let common_options = [
        "delimiter",
        "no_lowercase",
        "max_chars",
        "charset",
        "dots",
        "validation",
    ];
    // Transliteration is intentionally absent: its policy carries a `'static`
    // replacement map that a CLI cannot build from runtime input, so callers who
    // need it reach for the library.
    CommandSpec::new(["slugify"])
        .about("Generate a slug from input text.")
        .arg(ArgSpec::positional("input", 0, "TEXT").about("Text to slugify"))
        .arg(
            ArgSpec::option("--delimiter", "CHAR")
                .default("-")
                .about("Delimiter inserted for each run of filtered characters"),
        )
        .arg(
            ArgSpec::flag("--no-lowercase")
                .about("Keep the original case instead of lowercasing the slug"),
        )
        .arg(
            ArgSpec::option_i64("--max-chars", "N")
                // The largest count every supported target's `usize` holds.
                .range(0, i64::from(u32::MAX))
                .about("Cap the slug to at most N Unicode characters"),
        )
        .arg(
            ArgSpec::option_enum(
                "--charset",
                [
                    "unicode-alphanumeric",
                    "ascii-alphanumeric",
                    "unicode-letters-digits",
                    "unicode-letters-marks-digits",
                ],
            )
            .value_name("CHARSET")
            .default("unicode-alphanumeric")
            .about("Character set kept from the input after filtering"),
        )
        .arg(
            ArgSpec::option_enum("--dots", ["replace", "preserve", "preserve-between-digits"])
                .value_name("DOTS")
                .default("replace")
                .about("How input dots are handled before other characters become delimiters"),
        )
        .arg(
            ArgSpec::option_enum("--validation", ["none", "local-path", "url-path"])
                .value_name("VALIDATION")
                .default("none")
                .about("Validation applied to the generated slug"),
        )
        .arg(
            ArgSpec::option("--fallback", "SLUG").about(
                "Slug substituted when the generated slug would otherwise be empty; must satisfy the same character set, delimiter, dot, case and length rules",
            ),
        )
        .arg(
            ArgSpec::option("--fallback-verbatim", "SLUG").about(
                "Same, inserted exactly as written for a value that must match something already stored; only the --validation surface is checked",
            ),
        )
        .combination(
            Combination::new("slugify")
                .action("slugify")
                .about("Keep an empty slug when filtering removes every character")
                .required(["input"])
                .optional(common_options)
                .output(output()),
        )
        .combination(
            Combination::new("slugify-fallback")
                .action("slugify")
                .about("Replace an empty slug with a fallback that satisfies the configuration")
                .required(["input", "fallback"])
                .optional(common_options)
                .output(output()),
        )
        .combination(
            Combination::new("slugify-fallback-verbatim")
                .action("slugify")
                .about("Replace an empty slug with a stored value, checking only path validation")
                .required(["input", "fallback_verbatim"])
                .optional(common_options)
                .output(output()),
        )
}

fn validate_command() -> CommandSpec {
    CommandSpec::new(["validate"])
        .about("Validate an existing value as a path segment.")
        .arg(ArgSpec::positional("value", 0, "VALUE").about("Value to validate as a path segment"))
        .arg(
            ArgSpec::option_enum("--policy", ["local-path", "url-path"])
                .value_name("POLICY")
                .default("local-path")
                .about("Path-segment kind to validate against"),
        )
        .combination(
            Combination::new("validate")
                .action("validate")
                .required(["value"])
                .optional(["policy"])
                .output(output()),
        )
}

/// What a resolved invocation asks for, projected before any output sink opens.
enum Command {
    Slugify {
        input: String,
        config: SlugConfig,
    },
    Validate {
        value: String,
        policy: SlugValidationPolicy,
    },
    Skill(SkillCliRequest),
}

fn main() -> ExitCode {
    CliMain::new(cli_spec(), |_| {
        [
            ("slugify", project_slugify as CliHandler<Command>),
            ("validate", project_validate),
        ]
        .into_iter()
        .chain(SKILL_CLI_ACTIONS.map(|action| (action, project_skill as CliHandler<Command>)))
    })
    .run(std::env::args_os(), |command, _invocation, emitter| {
        Ok(match command {
            Command::Slugify { input, config } => match slugify(&input, &config) {
                Ok(result) => emitter.finish_result(json!({
                    "code": "slugify",
                    "slug": result.slug,
                    "changed_from_input": result.changed_from_input,
                })),
                Err(error) => finish_slug_error(emitter, &error)?,
            },
            Command::Validate { value, policy } => match validate_slug(&value, policy) {
                Ok(()) => emitter
                    .finish_result(json!({ "code": "validate", "value": value, "valid": true })),
                Err(error) => finish_slug_error(emitter, &error)?,
            },
            Command::Skill(request) => request.run(&SKILL_SPEC, emitter),
        })
    })
}

fn project_slugify(invocation: &ResolvedInvocation) -> Result<Command, CliStop> {
    // The registry has no single-character type, so this is the one argument
    // whose shape the parser cannot decide. It is refused here, before any
    // output sink opens, with the parser's own classification.
    let mut characters = invocation.text("delimiter")?.chars();
    let (Some(delimiter), None) = (characters.next(), characters.next()) else {
        return Err(CliStop::invalid_argument(
            "--delimiter must be exactly one character",
            "pass a single character, for example --delimiter -",
        ));
    };
    let empty_output_policy = match invocation.combination_id() {
        "slugify-fallback" => {
            EmptyOutputPolicy::UseFallbackSlug(invocation.text("fallback")?.to_string())
        }
        "slugify-fallback-verbatim" => EmptyOutputPolicy::UseVerbatimFallbackSlug(
            invocation.text("fallback_verbatim")?.to_string(),
        ),
        _ => EmptyOutputPolicy::KeepEmptySlug,
    };
    let config = SlugConfig {
        replacement_delimiter: delimiter,
        lowercase_enabled: !invocation.flag("no_lowercase")?,
        max_slug_chars: invocation.optional_integer::<usize>("max_chars")?,
        allowed_character_set: match invocation.text("charset")? {
            "ascii-alphanumeric" => AllowedCharacterSet::AsciiAlphanumericCharacters,
            "unicode-letters-digits" => AllowedCharacterSet::UnicodeLettersAndDecimalDigits,
            "unicode-letters-marks-digits" => {
                AllowedCharacterSet::UnicodeLettersMarksAndDecimalDigits
            }
            _ => AllowedCharacterSet::UnicodeAlphanumericCharacters,
        },
        dot_handling_policy: match invocation.text("dots")? {
            "preserve" => DotHandlingPolicy::PreserveAllDots,
            "preserve-between-digits" => DotHandlingPolicy::PreserveDotsBetweenDecimalDigits,
            _ => DotHandlingPolicy::ReplaceAllDots,
        },
        transliteration_policy: TransliterationPolicy::None,
        validation_policy: policy_of(invocation.text("validation")?),
        empty_output_policy,
    };
    Ok(Command::Slugify {
        input: invocation.text("input")?.to_string(),
        config,
    })
}

fn project_validate(invocation: &ResolvedInvocation) -> Result<Command, CliStop> {
    Ok(Command::Validate {
        value: invocation.text("value")?.to_string(),
        policy: policy_of(invocation.text("policy")?),
    })
}

fn project_skill(invocation: &ResolvedInvocation) -> Result<Command, CliStop> {
    SkillCliRequest::from_invocation(invocation).map(Command::Skill)
}

fn policy_of(name: &str) -> SlugValidationPolicy {
    match name {
        "local-path" => SlugValidationPolicy::LocalPathSegment,
        "url-path" => SlugValidationPolicy::UrlPathSegment,
        _ => SlugValidationPolicy::None,
    }
}

/// Report a library error in this surface's own vocabulary.
///
/// The message states what was wrong and is the library's; the remedy is a
/// thing the caller can type, so it belongs to whoever is being spoken to. A
/// Rust caller reaches for `EmptyOutputPolicy::UseVerbatimFallbackSlug`, and
/// naming that in the shared message would tell an agent holding a command
/// line to type something no command line has.
///
/// Each rule has its own `error.code`, so a caller branches on which rule
/// failed instead of parsing the message. A configuration the flags spelled
/// out wrongly exits 2 like any other invalid argument value; a value that
/// fails validation exits 1.
fn finish_slug_error(emitter: &mut ProcessEmitter, error: &SlugError) -> Result<u8, CliStop> {
    let (code, exit_code, hint) = slug_error_contract(error);
    let mut builder = json_error(code, &error.to_string());
    if let Some(hint) = hint {
        builder = builder.hint(hint);
    }
    let event = builder
        .build()
        .map_err(|build| CliStop::new(cli_invocation_invalid_event(&build.to_string()), 1))?;
    Ok(emitter.finish(event, exit_code))
}

fn slug_error_contract(error: &SlugError) -> (&'static str, u8, Option<&'static str>) {
    match error {
        SlugError::EmptyTransliterationPattern => ("empty_transliteration_pattern", 2, None),
        SlugError::DuplicateTransliterationPattern => {
            ("duplicate_transliteration_pattern", 2, None)
        }
        SlugError::FallbackViolatesConfig { .. } => (
            "fallback_violates_config",
            2,
            Some(
                "pass a --fallback this configuration could itself have produced, \
                 or --fallback-verbatim to insert the value as written",
            ),
        ),
        SlugError::EmptyFallbackSlug => (
            "empty_fallback_slug",
            2,
            Some("omit the fallback to keep an empty slug, or pass a nonempty value"),
        ),
        SlugError::AmbiguousReplacementDelimiter { .. } => (
            "ambiguous_replacement_delimiter",
            2,
            Some("pass a --delimiter this configuration filters out, such as `-` or `_`"),
        ),
        SlugError::EmptyPathSegment => ("empty_path_segment", 1, None),
        SlugError::PathSegmentSeparator { .. } => ("path_segment_separator", 1, None),
        SlugError::PathSegmentWhitespace { .. } => ("path_segment_whitespace", 1, None),
        SlugError::PathSegmentControlCharacter { .. } => {
            ("path_segment_control_character", 1, None)
        }
        SlugError::PathSegmentDotValue => ("path_segment_dot_value", 1, None),
        SlugError::UrlPathSegmentReservedCharacter { .. } => {
            ("url_path_segment_reserved_character", 1, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use agent_first_data::CliOutcome;

    use super::*;

    #[test]
    fn registry_builds_and_every_shape_is_reachable() {
        let cli = match cli_spec() {
            Ok(cli) => cli,
            Err(error) => panic!("registry must build: {error}"),
        };
        // Each generated argv must resolve back to the shape it came from, so
        // an overlapping or unreachable combination fails here rather than at a
        // caller's first invocation.
        let synthetics = cli.synthetic_invocations();
        assert!(!synthetics.is_empty(), "the registry generated no fixtures");
        for synthetic in synthetics {
            let argv = synthetic.argv.clone();
            match cli.resolve_from(argv.clone()) {
                Ok(CliOutcome::Run(invocation)) => assert_eq!(
                    invocation.combination_id(),
                    synthetic.combination_id,
                    "{argv:?} resolved to the wrong shape"
                ),
                Ok(_) => panic!("{argv:?} did not resolve to a run"),
                Err(error) => panic!("{argv:?} failed to resolve: {}", error.message),
            }
        }
    }

    #[test]
    fn skills_dir_excludes_scope() {
        let cli = match cli_spec() {
            Ok(cli) => cli,
            Err(error) => panic!("registry must build: {error}"),
        };
        let argv = [
            "afslug",
            "skill",
            "install",
            "--scope",
            "personal",
            "--skills-dir",
            "/tmp/skills",
        ];
        let error = match cli.resolve_from(argv) {
            Err(error) => error,
            Ok(_) => panic!("--skills-dir with --scope must be rejected"),
        };
        assert_eq!(
            error.rule,
            agent_first_data::CliErrorRule::UnregisteredCombination
        );
    }
}
