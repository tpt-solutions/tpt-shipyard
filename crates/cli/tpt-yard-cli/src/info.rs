//! Discoverability commands: `templates`, `schema`, `explain`,
//! `completions` and `doctor`.

use crate::args::{CliError, Parsed, SPECS};

/// `(name, one-line description)` of the project templates `new` accepts.
pub const TEMPLATES: &[(&str, &str)] = &[
    (
        "container-ship",
        "1400 TEU container ship, block erection in a drydock",
    ),
    ("submarine", "pressure-hull submarine, ring-section build"),
    ("orbital-truss", "orbital station truss assembled by robot"),
    ("habitat", "rotating habitat torus, segment assembly"),
    (
        "solar-array",
        "in-space additive manufacture of a solar array",
    ),
];

/// `(name, file, contents)` of the embedded JSON schemas.
const SCHEMAS: &[(&str, &str)] = &[
    (
        "vessel-project",
        include_str!("../schemas/vessel-project.schema.json"),
    ),
    (
        "hull-block-manifest",
        include_str!("../schemas/hull-block-manifest.schema.json"),
    ),
    (
        "orbital-structure",
        include_str!("../schemas/orbital-structure.schema.json"),
    ),
    (
        "weld-procedure",
        include_str!("../schemas/weld-procedure.schema.json"),
    ),
    (
        "stability-case",
        include_str!("../schemas/stability-case.schema.json"),
    ),
    (
        "hull-offsets",
        include_str!("../schemas/hull-offsets.table-schema.json"),
    ),
    (
        "scantling-rule-table",
        include_str!("../schemas/scantling-rule-table.schema.json"),
    ),
];

/// `(name, text)` of the criteria `explain` knows.
const EXPLANATIONS: &[(&str, &str)] = &[
    (
        "imo-area-30",
        "IMO 2008 IS Code, Part A, 2.2: the area under the righting-lever (GZ) curve up to 30 degrees of heel must be at least 0.055 metre-radians. It measures the energy the ship can absorb in a roll to 30 degrees. Check the clause numbering against your copy of the Code.",
    ),
    (
        "imo-area-40",
        "IMO 2008 IS Code, Part A, 2.2: the area under the GZ curve up to 40 degrees, or up to the downflooding angle if that is smaller, must be at least 0.090 metre-radians. Give the downflooding angle with --flooding-deg.",
    ),
    (
        "imo-area-30-40",
        "IMO 2008 IS Code, Part A, 2.2: the area under the GZ curve between 30 and 40 degrees (or the downflooding angle if smaller) must be at least 0.030 metre-radians, so the curve cannot collapse right after 30 degrees.",
    ),
    (
        "imo-gz-30",
        "IMO 2008 IS Code, Part A, 2.2: the righting lever must be at least 0.20 m at an angle of heel of 30 degrees or more. The command checks it at 30 degrees.",
    ),
    (
        "imo-max-gz-angle",
        "IMO 2008 IS Code, Part A, 2.2: the maximum righting lever should occur at a heel of at least 25 degrees. A curve still rising at the end of the computed range is only a lower bound.",
    ),
    (
        "imo-gm",
        "IMO 2008 IS Code, Part A, 2.2: the initial metacentric height GM, corrected for free-surface effects, must be at least 0.15 m.",
    ),
    (
        "damage-floor",
        "The damage screen's 0.05 m floor is an engineering screening value for a one-compartment flood, not a SOLAS pass mark: the regulations judge survivability by the attained subdivision index.",
    ),
    (
        "exit-codes",
        "0 ok; 1 a check failed (`validate`, `stability --strict`); 2 usage error (bad flag or argument); 3 runtime or I/O failure (missing file, unwritable output).",
    ),
];

/// `templates`: list the project templates.
pub fn templates(json_mode: bool) -> Result<(), CliError> {
    if json_mode {
        let items: Vec<String> = TEMPLATES
            .iter()
            .map(|(n, d)| {
                format!(
                    "{{\"name\":\"{}\",\"description\":\"{}\"}}",
                    crate::args::json_escape(n),
                    crate::args::json_escape(d)
                )
            })
            .collect();
        println!("[{}]", items.join(","));
    } else {
        for (name, desc) in TEMPLATES {
            println!("{name:<16} {desc}");
        }
        println!("\nUse: tpt-yard new <template> [NAME] [--out FILE]");
    }
    Ok(())
}

/// `schema [NAME]`: print an embedded JSON schema, or list them.
pub fn schema(p: &Parsed) -> Result<(), CliError> {
    match p.pos(0) {
        None => {
            for (name, _) in SCHEMAS {
                println!("{name}");
            }
            Ok(())
        }
        Some(name) => {
            let (_, text) = SCHEMAS.iter().find(|(n, _)| *n == name).ok_or_else(|| {
                CliError::Usage(format!(
                    "unknown schema '{name}' (known: {})",
                    SCHEMAS
                        .iter()
                        .map(|(n, _)| *n)
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?;
            print!("{text}");
            Ok(())
        }
    }
}

/// `explain [CRITERION]`: what a check means; lists the topics.
pub fn explain(p: &Parsed) -> Result<(), CliError> {
    match p.pos(0) {
        None => {
            for (name, _) in EXPLANATIONS {
                println!("{name}");
            }
            Ok(())
        }
        Some(name) => {
            let (_, text) = EXPLANATIONS
                .iter()
                .find(|(n, _)| *n == name)
                .ok_or_else(|| {
                    CliError::Usage(format!(
                        "no explanation for '{name}' (known: {})",
                        EXPLANATIONS
                            .iter()
                            .map(|(n, _)| *n)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                })?;
            println!("{text}");
            Ok(())
        }
    }
}

/// Every command name (the spec commands plus the built-ins).
fn command_names() -> Vec<&'static str> {
    let mut v: Vec<&str> = SPECS.iter().map(|s| s.name).collect();
    v.extend(["help"]);
    v.sort_unstable();
    v
}

/// `completions <bash|zsh|fish|powershell>`: a completion script for the
/// commands and each command's flags, generated from the argument specs.
pub fn completions(p: &Parsed) -> Result<(), CliError> {
    let shell = p.pos(0).unwrap_or_default();
    let names = command_names().join(" ");
    let flags_of = |cmd: &str| -> String {
        SPECS
            .iter()
            .find(|s| s.name == cmd)
            .map(|s| {
                s.values
                    .iter()
                    .chain(s.switches)
                    .map(|f| format!("--{f}"))
                    .chain(["--json".to_string(), "--help".to_string()])
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    };
    match shell {
        "bash" => {
            println!("_tpt_yard() {{");
            println!("  local cur=\"${{COMP_WORDS[COMP_CWORD]}}\" cmd=\"${{COMP_WORDS[1]}}\"");
            println!("  if [ \"$COMP_CWORD\" -eq 1 ]; then");
            println!("    COMPREPLY=($(compgen -W \"{names} --help --version\" -- \"$cur\"))");
            println!("    return");
            println!("  fi");
            println!("  case \"$cmd\" in");
            for c in SPECS.iter().map(|s| s.name) {
                println!(
                    "    {c}) COMPREPLY=($(compgen -W \"{}\" -- \"$cur\")) ;;",
                    flags_of(c)
                );
            }
            println!("  esac");
            println!("}}");
            println!("complete -o default -F _tpt_yard tpt-yard");
        }
        "zsh" => {
            println!("#compdef tpt-yard");
            println!("_tpt_yard() {{");
            println!("  local -a commands");
            println!("  commands=({names})");
            println!("  if (( CURRENT == 2 )); then");
            println!("    _describe 'command' commands");
            println!("    return");
            println!("  fi");
            println!("  case $words[2] in");
            for c in SPECS.iter().map(|s| s.name) {
                println!("    {c}) _arguments '*:file:_files' {} ;;", {
                    flags_of(c)
                        .split(' ')
                        .map(|f| format!("'{f}'"))
                        .collect::<Vec<_>>()
                        .join(" ")
                });
            }
            println!("  esac");
            println!("}}");
            println!("_tpt_yard \"$@\"");
        }
        "fish" => {
            for c in command_names() {
                println!("complete -c tpt-yard -n '__fish_use_subcommand' -a {c}");
            }
            for s in SPECS {
                for f in s.values.iter().chain(s.switches) {
                    println!(
                        "complete -c tpt-yard -n '__fish_seen_subcommand_from {}' -l {f}",
                        s.name
                    );
                }
            }
        }
        "powershell" => {
            println!("Register-ArgumentCompleter -Native -CommandName tpt-yard -ScriptBlock {{");
            println!("  param($wordToComplete, $commandAst, $cursorPosition)");
            println!("  $words = $commandAst.CommandElements | ForEach-Object {{ $_.ToString() }}");
            println!("  if ($words.Count -le 2) {{");
            println!(
                "    '{}'.Split(' ') | Where-Object {{ $_ -like \"$wordToComplete*\" }}",
                names
            );
            println!("  }} else {{");
            println!("    switch ($words[1]) {{");
            for c in SPECS.iter().map(|s| s.name) {
                println!(
                    "      '{c}' {{ '{}'.Split(' ') | Where-Object {{ $_ -like \"$wordToComplete*\" }} }}",
                    flags_of(c)
                );
            }
            println!("    }}");
            println!("  }}");
            println!("}}");
        }
        other => {
            return Err(CliError::Usage(format!(
                "unknown shell '{other}' (use bash, zsh, fish or powershell)"
            )))
        }
    }
    Ok(())
}

/// `doctor`: report the tool version and that the embedded data is intact.
pub fn doctor(json_mode: bool) -> Result<(), CliError> {
    let schemas_ok = SCHEMAS
        .iter()
        .all(|(_, t)| tpt_yard_core::json::Value::parse(t).is_ok());
    let version = env!("CARGO_PKG_VERSION");
    if json_mode {
        println!(
            "{{\"version\":\"{version}\",\"schemas\":{},\"schemas_parse\":{schemas_ok},\"templates\":{},\"commands\":{}}}",
            SCHEMAS.len(),
            TEMPLATES.len(),
            command_names().len()
        );
    } else {
        println!("tpt-yard {version}");
        println!(
            "{} commands, {} templates, {} embedded schemas ({})",
            command_names().len(),
            TEMPLATES.len(),
            SCHEMAS.len(),
            if schemas_ok {
                "all parse"
            } else {
                "SOME DO NOT PARSE"
            }
        );
    }
    if schemas_ok {
        Ok(())
    } else {
        Err(CliError::Failed(
            "an embedded schema is not valid JSON".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_embedded_schema_is_valid_json_and_templates_match_new() {
        for (name, text) in SCHEMAS {
            assert!(tpt_yard_core::json::Value::parse(text).is_ok(), "{name}");
        }
        for (name, _) in TEMPLATES {
            let spec = crate::args::spec_for("new").unwrap();
            assert!(crate::args::parse(&[name], spec).is_ok());
        }
        for (name, text) in EXPLANATIONS {
            assert!(!name.is_empty() && text.len() > 20);
        }
    }

    /// The crate carries copies of the repository schemas (a published
    /// crate cannot reach outside its folder); they must not drift.
    #[test]
    fn embedded_schemas_match_the_repository_copies() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../schemas");
        if !root.exists() {
            return; // building from a published tarball
        }
        for entry in std::fs::read_dir(root).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") {
                continue;
            }
            let embedded = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("schemas")
                    .join(&name),
            )
            .unwrap_or_else(|_| panic!("copy {name} into crates/cli/tpt-yard-cli/schemas/"));
            let norm = |t: &str| t.replace('\r', "");
            assert_eq!(
                norm(&embedded),
                norm(&std::fs::read_to_string(entry.path()).unwrap()),
                "{name} drifted: re-copy it"
            );
        }
    }

    #[test]
    fn completion_scripts_list_commands_and_flags() {
        let names = command_names().join(" ");
        assert!(names.contains("stability") && names.contains("import-hull"));
        let flags: Vec<&str> = SPECS
            .iter()
            .find(|s| s.name == "stability")
            .unwrap()
            .values
            .to_vec();
        assert!(flags.contains(&"flooding-deg"));
    }
}
