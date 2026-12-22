# Claude Code plugin

The plugin in `plugins/ghostpane`: MCP server, usage skill and agents. Users get it from the default branch
(`development`), ahead of releases.

## Layout

* `.claude-plugin/marketplace.json` (marketplace `ghostpane`) lists `plugins/ghostpane`.
* `.mcp.json` runs `ghostpane mcp --shared` (tools `mcp__plugin_ghostpane_ghostpane__*`).
* `skills/browser/SKILL.md` is the usage skill (`ghostpane:browser`).
* `agents/` has `browse` (Haiku: reading a site, getting data out, a simple form, a login or CAPTCHA handoff) and
  `ui-check` (Sonnet: judging a screen against the project's design rules and UI skills). Both preload the skill
  and report only their result, so the calling agent's context stays small. Plugin agents ignore `hooks`,
  `mcpServers` and `permissionMode` in their frontmatter.

Keep the skill and the agents in step with the tools (names, parameters, behaviour).

## Checking it

* `claude plugin validate ./plugins/ghostpane --strict` and `claude plugin validate ./`.
* Try it with `claude -p ... --plugin-dir ./plugins/ghostpane` and the development app first on the `PATH`.
