# MCP server

The MCP server (`crates/mcp`): stdio and HTTP, tab ownership and how tool calls run.

## stdout belongs to the protocol

MCP mode keeps a duplicate of stdout for the protocol and points fd 1 at stderr before CEF starts, so nothing else
(Chromium, subprocesses) can write into the protocol stream.

## Actions on one tab take turns

MCP actions on one tab take turns (a per-tab lock in the server): agents send tool calls in parallel, and a click
measured while an earlier click is still closing a dialog lands on the dialog.

## Tab ownership

Tab ownership (`crates/mcp/src/host.rs`): every MCP client (the stdio connection, each HTTP session) has its own
`ClientId` on the bridge; `Host` records who opened each tab and when an agent last used it. Only the owner lists
and uses a tab (`tabs`, every tool with a tab, `PollOp` of its operations, its responses in `network_list` and
`network_get`); tabs without an owner (a page's popup) are open to all. The window and the viewer show all. The
server's
`ClientGuard` sends `ClientGone` when the last copy of a client's server drops (rmcp ends a session on `DELETE` or
after its `keep_alive`), and the client's tabs close. `--tab-idle-timeout` (15 min) closes unused tabs, except while
the user has control or a domain is asked; a late call on such a tab says why. rmcp's `keep_alive` is set 5 min
above the timeout, so the tab timeout decides, not the session's (rmcp's default of 5 min would close tabs of an
agent that thinks for a while).

## HTTP authentication

HTTP auth: bearer header, `ghostpane_token` cookie or `?token=`; a query token gets the cookie set (HttpOnly,
SameSite=Strict, 30 days) when the token is cookie-safe, so notification links can leave the token out.
