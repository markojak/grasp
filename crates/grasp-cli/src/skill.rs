use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

pub const EMBEDDED_SKILL_MD: &str = include_str!("../assets/SKILL.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentTarget {
    Devin,
    Claude,
    Codex,
}

impl AgentTarget {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "devin" => Ok(Self::Devin),
            "claude" | "claude-code" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            other => anyhow::bail!("unknown --agent `{other}`; expected devin, claude, or codex"),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Devin => "Devin",
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }

    pub fn install_path(&self, root: &Path, global: bool) -> Result<PathBuf> {
        if global {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .ok_or_else(|| {
                    anyhow::anyhow!("HOME / USERPROFILE environment variable is not set")
                })?;
            Ok(match self {
                Self::Devin => home.join(".config/devin/skills/grasp/SKILL.md"),
                Self::Claude => home.join(".claude/skills/grasp/SKILL.md"),
                Self::Codex => home.join(".codex/skills/grasp/SKILL.md"),
            })
        } else {
            Ok(match self {
                Self::Devin => root.join(".devin/skills/grasp/SKILL.md"),
                Self::Claude => root.join(".claude/skills/grasp/SKILL.md"),
                Self::Codex => root.join(".codex/skills/grasp/SKILL.md"),
            })
        }
    }
}

#[derive(Debug, Clone)]
pub struct SkillCliArgs {
    pub agents: Vec<String>,
    pub global: bool,
    pub yes: bool,
    pub print_only: bool,
    pub root: Option<PathBuf>,
}

pub fn run_skill(args: SkillCliArgs) -> Result<()> {
    if args.print_only {
        print!("{EMBEDDED_SKILL_MD}");
        return Ok(());
    }

    let root = match args.root {
        Some(r) => r,
        None => std::env::current_dir().context("failed to determine current directory")?,
    };

    let targets: Vec<AgentTarget> = if !args.agents.is_empty() {
        args.agents
            .iter()
            .map(|a| AgentTarget::parse(a))
            .collect::<Result<Vec<_>>>()?
    } else if args.yes {
        vec![AgentTarget::Devin, AgentTarget::Claude, AgentTarget::Codex]
    } else {
        cliclack::intro("grasp skill — install the coding-agent skill")?;
        let chosen: Vec<&str> = cliclack::multiselect("Choose coding agents to install for")
            .item("devin", "Devin", ".devin/skills/grasp/SKILL.md")
            .item("claude", "Claude Code", ".claude/skills/grasp/SKILL.md")
            .item("codex", "Codex", ".codex/skills/grasp/SKILL.md")
            .initial_values(vec!["devin", "claude", "codex"])
            .interact()?;
        chosen
            .into_iter()
            .map(AgentTarget::parse)
            .collect::<Result<Vec<_>>>()?
    };

    let mut installed = Vec::new();
    for target in targets {
        let dest = target.install_path(&root, args.global)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        fs::write(&dest, EMBEDDED_SKILL_MD)
            .with_context(|| format!("failed to write {}", dest.display()))?;
        installed.push((target.label(), dest));
    }

    if args.yes || !args.agents.is_empty() {
        for (label, path) in installed {
            println!("Installed grasp skill for {label} -> {}", path.display());
        }
    } else {
        let summary = installed
            .iter()
            .map(|(l, p)| format!("{l}: {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n");
        cliclack::outro(format!("Installed grasp skill:\n{summary}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_embedded_skill_into_project_targets() {
        let dir = std::env::temp_dir().join(format!("grasp-skill-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        run_skill(SkillCliArgs {
            agents: vec!["devin".into(), "claude".into(), "codex".into()],
            global: false,
            yes: true,
            print_only: false,
            root: Some(dir.clone()),
        })
        .unwrap();

        for rel in [
            ".devin/skills/grasp/SKILL.md",
            ".claude/skills/grasp/SKILL.md",
            ".codex/skills/grasp/SKILL.md",
        ] {
            let content = fs::read_to_string(dir.join(rel)).unwrap();
            assert_eq!(content, EMBEDDED_SKILL_MD);
            assert!(content.contains("name: grasp"));
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
