use anyhow::{Context, Result, bail, ensure};
use rmcp::{
    RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService,
    transport::TokioChildProcess,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{BufRead, BufReader, ErrorKind},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{process::Command, time::timeout};

const BUILTINS: &[&str] = &["read", "edit", "run", "inspect"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    instructions: String,
    tools: Vec<String>,
    #[serde(default)]
    mcp: BTreeMap<String, ServerConfig>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerConfig {
    command: Vec<String>,
    tools: Vec<String>,
}

#[derive(Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

#[derive(Default)]
pub struct Profile {
    pub instructions: String,
    pub tools: Vec<String>,
    pub skills: Vec<Skill>,
    pub mcp_tools: Vec<Value>,
    config: BTreeMap<String, ServerConfig>,
    servers: BTreeMap<String, RunningService<RoleClient, ()>>,
}

impl Profile {
    pub async fn load(
        name: &str,
        workspace: &Path,
        saved: Option<&Value>,
        seen: &BTreeMap<&str, &str>,
    ) -> Result<Self> {
        ensure!(
            Path::new(name).file_name().is_some_and(|part| part == name),
            "invalid profile name: {name}"
        );
        let root = crate::xdg("XDG_CONFIG_HOME", ".config")?;
        ensure!(root.is_absolute(), "profile config root must be absolute");
        let dir = root.join("agent/profiles").join(name);
        let (cfg, skills) = match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == ErrorKind::NotFound && name == "dev" => (Config {
                instructions: "Make the smallest change that meets the goal and verify it against the actual workspace.".into(),
                tools: ["read", "edit", "run"].map(str::to_owned).into(),
                mcp: BTreeMap::new(),
            }, Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("profile {}", dir.display())),
            Ok(_) => {
                let path = dir.join("profile.toml");
                let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
                let cfg: Config = toml::from_str(&text).with_context(|| path.display().to_string())?;
                (cfg, skills(&dir.join("skills"))?)
            }
        };
        // Reject a substituted command or handbook before starting any profile process.
        if let Some(old) = saved {
            ensure!(
                old["instructions"] == cfg.instructions
                    && old["tools"] == json!(cfg.tools)
                    && old["mcp"] == json!(cfg.mcp),
                "profile {} changed; restore it or start a new session",
                dir.join("profile.toml").display()
            );
            let index = json!(skills);
            let before = old["skills"]
                .as_array()
                .context("invalid saved skill index")?;
            let now = index.as_array().unwrap();
            if let Some(s) = now
                .iter()
                .find(|s| !before.contains(s))
                .or_else(|| before.iter().find(|s| !now.contains(s)))
            {
                bail!("skill index changed: {}", s["path"]);
            }
            let mut handbooks = BTreeMap::new();
            for skill in &skills {
                let p = skill.path.to_string_lossy();
                if let Some(base) = seen.get(p.as_ref()) {
                    handbooks.insert(p.into_owned(), (*base).to_owned());
                }
            }
            crate::files::verify(handbooks)
                .await
                .context("previously read skill changed")?;
        }
        let mut names = HashSet::new();
        for tool in &cfg.tools {
            ensure!(
                BUILTINS.contains(&tool.as_str()),
                "{name}: unknown built-in {tool}"
            );
            ensure!(names.insert(tool.as_str()), "{name}: duplicate tool {tool}");
        }
        ensure!(
            skills.is_empty() || names.contains("read"),
            "{name}: skills require read"
        );
        names.extend(BUILTINS.iter().copied());
        names.extend(["monitor", "delegate"]);
        let mut servers = BTreeMap::new();
        let mut mcp_tools = Vec::new();
        for (server, spec) in &cfg.mcp {
            ensure!(!spec.tools.is_empty(), "MCP {server}: empty tool selection");
            for tool in &spec.tools {
                ensure!(
                    names.insert(tool.as_str()),
                    "MCP {server}: duplicate tool {tool}"
                );
            }
            let program = Path::new(
                spec.command
                    .first()
                    .filter(|s| !s.is_empty())
                    .with_context(|| format!("MCP {server}: missing executable"))?,
            );
            let exe = if program.as_os_str().as_encoded_bytes().contains(&b'/') {
                dir.join(program)
            } else {
                program.into()
            };
            let mut cmd = Command::new(exe);
            cmd.args(&spec.command[1..])
                .current_dir(workspace)
                .env_remove("LLMUX_API_KEY")
                .env_remove("LLMUX_BASE_URL")
                .kill_on_drop(true);
            let start = async {
                let client = ().serve(TokioChildProcess::new(cmd)?).await?;
                let tools = client.list_all_tools().await?;
                for name in &spec.tools {
                    let mut found = tools.iter().filter(|t| t.name.as_ref() == name);
                    let t = found
                        .next()
                        .with_context(|| format!("tool not found: {name}"))?;
                    ensure!(
                        found.next().is_none(),
                        "server advertised duplicate tool {name}"
                    );
                    let schema = json!({"type":"function","name":name,
                        "description":t.description.as_deref().unwrap_or(""),"parameters":&*t.input_schema});
                    if let Some(old) = saved {
                        ensure!(
                            old["schemas"]
                                .as_array()
                                .is_some_and(|a| a.contains(&schema)),
                            "tool schema changed: {name}; restore it or start a new session"
                        );
                    }
                    mcp_tools.push(schema);
                }
                Ok::<_, anyhow::Error>(client)
            };
            let client = timeout(Duration::from_secs(15), start)
                .await
                .with_context(|| format!("MCP {server}: initialization timed out"))?
                .with_context(|| format!("MCP {server}"))?;
            servers.insert(server.clone(), client);
        }
        Ok(Self {
            instructions: cfg.instructions,
            tools: cfg.tools,
            skills,
            mcp_tools,
            config: cfg.mcp,
            servers,
        })
    }

    pub fn identity(&self) -> Value {
        json!({"instructions":self.instructions,"tools":self.tools,"skills":self.skills,
               "mcp":self.config,"schemas":self.mcp_tools})
    }

    pub async fn call(&mut self, name: &str, args: Value) -> Result<Value> {
        let (server, _) = self
            .config
            .iter()
            .find(|(_, spec)| spec.tools.iter().any(|t| t == name))
            .with_context(|| format!("MCP tool not enabled: {name}"))?;
        let Value::Object(args) = args else {
            bail!("MCP {server}/{name}: expected an argument object")
        };
        let result = self.servers[server]
            .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(args))
            .await
            .with_context(|| format!("MCP {server}/{name}"))?;
        if result.is_error == Some(true) {
            bail!(
                "MCP {server}/{name}: {}",
                serde_json::to_string(&result.content)?
            );
        }
        Ok(serde_json::to_value(result)?)
    }
}

fn skills(dir: &Path) -> Result<Vec<Skill>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| dir.display().to_string()),
    };
    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !fs::metadata(entry.path())?.is_dir() {
            continue;
        }
        let path = entry.path().join("SKILL.md");
        let (name, description) = frontmatter(&path).with_context(|| path.display().to_string())?;
        ensure!(
            entry.file_name() == name.as_str(),
            "{}: skill name does not match directory",
            path.display()
        );
        skills.push(Skill {
            name,
            description,
            path,
        });
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(skills)
}

fn frontmatter(path: &Path) -> Result<(String, String)> {
    #[derive(Deserialize)]
    struct Header {
        name: String,
        description: String,
    }
    let mut lines = BufReader::new(fs::File::open(path)?).lines();
    ensure!(
        lines.next().transpose()?.as_deref() == Some("---"),
        "missing YAML frontmatter"
    );
    let mut yaml = String::new();
    for line in lines {
        let line = line?;
        if line == "---" {
            let Header { name, description } = serde_yaml::from_str(&yaml)?;
            ensure!(!description.trim().is_empty(), "empty skill description");
            return Ok((name, description));
        }
        yaml.push_str(&line);
        yaml.push('\n');
    }
    bail!("unterminated YAML frontmatter")
}
