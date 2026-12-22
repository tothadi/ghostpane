# GhostPane docs

How each part of GhostPane works inside, with the gotchas found along the way. For what GhostPane is and how to
use it, see the [README](../README.md); for the rules of working on it, [CLAUDE.md](../CLAUDE.md).

| Doc | Covers |
| --- | --- |
| [building.md](building.md) | build and run, development commands, the CEF distribution, debugging |
| [testing.md](testing.md) | which test after which change, soak test, fingerprint check |
| [engine.md](engine.md) | CEF handlers, profiles, request contexts, OSR, page access, snapshots, mouse paths, network capture, domain rules |
| [fingerprint.md](fingerprint.md) | what pages see, open differences from Chrome, variants and the codecs build |
| [window.md](window.md) | native window, overlay, timeline, takeover, event loop, rendering |
| [viewer.md](viewer.md) | remote viewer, its input, recording and replay |
| [mcp-server.md](mcp-server.md) | stdio and HTTP, tab ownership, idle timeout, auth |
| [service.md](service.md) | local service, `mcp --shared`, memory guard, shutdown |
| [platforms.md](platforms.md) | macOS bundle and launching, Linux headless, GPU, sandbox |
| [releases-and-ci.md](releases-and-ci.md) | releases, packages, CEF updates, CI |
| [claude-plugin.md](claude-plugin.md) | the Claude Code plugin, skill and agents |
| [compare-mode.md](compare-mode.md), [passkeys.md](passkeys.md), [tab-sizes.md](tab-sizes.md) | those features' internals |
