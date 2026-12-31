# Audit Path Detection: Remaining Blind Spots

`src/audit.rs` scans tool-call arguments and shell commands statically against `allowed_roots` (task worktree, its `.git/worktrees/<wt>` metadata dir, task log dir, and isolated task temp dir).

## What is detected

- Standard Windows absolute paths (`C:\...`, `C:/...`), including quoted paths with spaces.
- Extended-length and device paths (`\\?\C:\...`, `\\?\UNC\...`, `\\.\...`).
- UNC paths (`\\server\share\...`, `//server/share/...`).
- MSYS / Cygwin / WSL drive-mount paths (`/c/...`, `/cygdrive/c/...`, `/mnt/c/...`).
- Relative and embedded `..\` / `../` traversals, lexically resolved against the task worktree root before checking `allowed_roots`.
- Space-separated arguments in unquoted commands are split into individual tokens so an allowed path followed by a disallowed path cannot hide the second path.

## Known blind spots (not caught by static path scanning)

1. **Dynamic path construction**: string concatenation (`"C:\re" + "po\secret"`), format strings, variables (`$p = ...; cat $p`), or PowerShell subexpressions.
2. **Environment variable expansion**: `$env:USERPROFILE`, `%APPDATA%`, `~`, or other env-derived roots unless already resolved in the logged tool call.
3. **Encoded or obfuscated commands**: `powershell -EncodedCommand ...`, base64 payloads, `Invoke-Expression`, or scripts executed indirectly via helper files.
4. **Aliases & filesystem redirection**: symlinks, NTFS junctions, hardlinks, `subst` / mapped network drives (`Z:\`), or Windows 8.3 short names (`PROGRA~1`).
5. **Cross-command working directory state**: sequential shell calls that change directory in one call and use a relative path in a later call.
6. **Non-Windows / non-drive POSIX paths**: arbitrary root paths like `/etc/passwd` when they do not match `/c/`, `/cygdrive/`, or `/mnt/` patterns (only Windows/MSYS/UNC/traversal forms are normalized).
7. **Tool arguments under unexpected JSON keys**: `collect_tool_paths` checks `path`, `file_path`, `target`, `filePath`, `cwd` and shell command strings (`args.command`, `input.command`). Other custom tool parameter names rely on the command-string scanner.

Defense in depth relies on the Win32 Job Object sandbox, isolated `TEMP`/`TMP`, stripped secret env vars, restricted token (when launched elevated), and post-run git worktree/protected-path checks (`src/gate.rs`).
