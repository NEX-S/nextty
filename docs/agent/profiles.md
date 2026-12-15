# Native profiles: one directory per workflow

A profile answers three questions: what counts as delivery, which tools are available, and which manuals are worth reading on demand. Each session selects one profile. The same host owns the model, default goal, monitor, delegation and context threshold; profiles do not redefine them.

## Minimal profile

`nextty agent --profile review "Which files are uncommitted?"` reads `$XDG_CONFIG_HOME/agent/profiles/review/profile.toml`. Without an XDG setting the root is `~/.config/agent/profiles/`. The directory name is the profile name; there is no registry. New sessions without `--profile` use nextty's `agent_profile`, defaulting to `dev`. The built-in development profile applies unless a user version exists, in which case it replaces the whole profile, without field merging. A missing named profile or invalid configuration reports an error rather than falling back to dev. Other clients' project configurations are not scanned.

A read-only profile needs just this file. Tool results still go to the selected model provider:

```toml
instructions = "Check the lockfile and bundled licenses. Cite the component version and file location for every finding."
tools = ["read"]
```

Both fields are required. `instructions` is a short standing instruction; `tools` lists built-ins offered to the model (`read`, `edit`, `run`, `inspect`). Built-in dev selects the first three and includes no MCP or Skills. Unknown fields, unknown tools and duplicate names are configuration errors, not ignored or completed automatically. No extra files are needed without Skills or external tools. There is no inheritance chain and changing workflow does not require another agent process.

## Add a Skill for longer procedures

Each `skills/<name>/SKILL.md` is a manual following the [Agent Skills directory and frontmatter conventions](https://agentskills.io/specification). Only immediate skill directories under the **current profile** are indexed. The YAML `name` matches the directory and `description` states when the skill applies. Initially the model sees only names, descriptions and locations. It uses the existing `read` tool for a matching manual and resolves relative references against the manual's directory. Declaring a skill without `read` is an error; tools are not added implicitly. Reading a manual does not execute scripts or change the goal.

## Declare an MCP service for external tools

Append this example to a read-only profile:

```toml
[mcp.git]
command = ["mcp-server-git", "--repository", "."]
tools = ["git_status"]
```

The optional `[mcp.git]` declares a service named `git` within this profile. Its `command` is a nonempty argv array: executable followed by arguments, with no shell. Bare commands use PATH; executable names containing a relative path resolve against the profile directory. **The service's working directory is the current workspace**, so `--repository .` selects the target repository, not the configuration directory. Install [mcp-server-git](https://github.com/modelcontextprotocol/servers/tree/main/src/git) locally for this example; the CLI does not install it.

The first version supports only local [MCP stdio](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) [tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools). On activation the host starts declared services only, initializes them and consumes all `tools/list` pages. Each service must explicitly list original tool names in `tools`. Only their names, descriptions and input schemas reach the model; calls route by name to the service's `tools/call`. Built-ins and selected external tools share a namespace. Name collisions, missing tools and startup errors identify their source and stop loading. Command arguments are for startup, not credentials. Service processes are cleaned up with the session. A profile is a working agreement, not permission isolation.

To let the local parent report a reproducible nextty defect while working in any directory, enable the [bundled feedback MCP](research/feedback.md) in that profile. No Python package, running daemon or network collector is needed.

## Choose worker profiles

For an independent review, install these two files under the same profile root:

```toml
# maintainer/profile.toml
instructions = "Read the changed modules. Ask review for an independent check of each public contract. Fix and test confirmed issues."
tools = ["read", "edit", "run"]
delegates = ["review"]
```

```toml
# review/profile.toml
instructions = "Check the assigned public contract against its callers. Cite the file and report uncertainty."
tools = ["read"]
```

Run `nextty agent --profile maintainer "Review the changes to the parser"`. A profile with `read` receives `monitor` and `delegate`. When `delegates` lists roles, every assignment must name one of them. The parent sees their names and short instructions. A worker gets the selected role's instructions and Skill index; it can read those exact manuals and its assigned files, not their neighboring directories. Child roles do not activate their own MCP services or delegates. Assign both a contract and its caller if the reviewer needs both.

Only the intersection of parent tools, worker tools and the assignment is granted. For instance, the read-only reviewer above cannot edit even if the parent requests a write. A coding role needs `edit` plus named write targets, and `run` plus an exact check argv. PTY, MCP and binary inspection stay with the parent; pass bounded text evidence to the worker. Without a delegates list the existing generic worker is available; a generic read-only investigation may request additional file reads. See [local coding workers](architecture.md#local-coding-workers).

Put procedures in Skills: e.g. “discover modules, review each, then inspect only those reporting a changed contract.” The same Session can delegate one item or a batch and decide its next step from the results. The host enforces tool and version boundaries, not that the model followed every step of the prose. Use an ordinary checked-in script and an acceptance command when a procedure must be deterministic.

## Recovery

The session pins the root configuration, Skill index, selected MCP schemas and versions of root manuals actually read. It also pins each allowed worker's effective instructions, tools and manual versions before dispatch. `resume` stops if those inputs differ; restore the original versions or start a new session. Reconnecting a service does not replay calls whose outcomes are unknown. See [what survives a crash](architecture.md#what-survives-a-crash).

An SSH panel does not load local profile tools, Skills or MCP. The workspace daemon accesses the remote terminals and files.

**The directory is the distribution boundary** for an external repository. Put short rules in `profile.toml`, long procedures under `skills/`, and declare services only for external tools actually needed. The host need not recognize `claude-x` directories, hooks or installers.
