# Claude Desktop profiles on Windows

Use this experimental feature to keep a routed Claude Desktop window and separate official windows open together. It requires the Microsoft Store installation. It launches the same application with another data directory. A profile is not a security boundary or a second Windows user.

1. Keep your usual provider selected for Claude Desktop.
2. Open Settings → App config → Claude Desktop → Clone Claude Desktop.
3. Enter a name. Leave the directory blank to create a new folder, or select an empty folder or an existing isolated root containing Claude and Code. Do not select the main application directory.
4. Save and open the profile from the sidebar. Sign in through Claude. The system login callback may still open the default window.
5. Use Manage to rename the profile. Names are independent of usage IDs. Unlink removes the registration and keeps the files. Registering the same directory again currently assigns a new ID.

Each additional window uses separate Claude, Code, Roaming and Claude-3p directories. The launcher does not copy credentials or transcripts. Each profile has its own provider, mode (direct, route or stack), stack members, gateway and restart policy, and its own gateway token.

## Creating, copying, unlinking and deleting

- **Copy settings from** (in the new profile dialog) copies provider, mode, stack members, gateway and restart policy. Accounts, chats and gateway tokens are never copied; the new profile gets its own token.
- **Unlink and keep files** removes the registration only.
- **Delete data…** removes the registration and the data folder after you type the profile name. Only folders CC Switch created itself (the blank-directory option, under `%LOCALAPPDATA%\CCSwitchProfiles`) can be deleted. A folder you picked is never deleted: unlink it instead.

## SSH gateway

Settings → App config → SSH gateway stores the HTTPS address of a remote Claude Desktop gateway (for example behind an SSH tunnel). Only `https://` addresses without credentials, query or fragment are accepted. **Test connection** calls `/health` on that host without sending any token and reports DNS, refused, TLS, timeout, credential and not-a-gateway failures separately. Conversations are not copied and sessions without a recorded profile are not attributed. Importing remote usage records is not implemented yet.

## Usage

With profiles registered, Desktop · Router selects proxy traffic. Named profiles select recorded Code usage under Code/projects or Usage/projects inside that profile. The normal Claude total still includes the desktop gateway, so do not add the aggregate to its subset. The feature cannot measure unlogged web chats, subscription balances or SSH sessions without imported records. An empty view means no attributable records were found.

## Restart prompts

Enable the Windows prompts under Settings → General, or per profile under Manage → Restart policy (never, ask, automatic). Manage → Restart asks for a restart on demand. CC Switch observes the saved mode, routing target and selected provider. It waits briefly for the change to settle, then asks before terminating a matching main desktop process. No is the default. Confirming can interrupt running tasks and lose unsaved work. The Codex package can host ChatGPT in the same process. Leave its option off while working in that application.

Processes with a custom user data directory, helper processes and CLI executables are excluded. Closed applications stay closed. A normal close is tried first. If the window is still open, a second dialog offers to force quit. If the application or route changes (or the process is replaced by one with another PID) before confirmation, the restart is skipped. No background script is required.
