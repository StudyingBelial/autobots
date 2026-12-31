# CodeGraph and Pi Baseline (Step 0.3)

Recorded on 2026-12-31 at commit `5f3102d`.

## `pi`

- **Status**: Available
- **Path**: `C:\Users\socia\.pi\agent\bin\pi.cmd`
- **Command**: `pi --version`
- **Output**:
  ```text
  1.11.0
  ```

## `codegraph`

- **Status**: **UNAVAILABLE**
- **Command**: `codegraph --help`
- **Result**: Not found on `PATH`.
- **Checks performed**:
  - `Get-Command codegraph` → not found.
  - Checked common install paths: `%APPDATA%\npm\codegraph{.cmd,.exe,}`, `%LOCALAPPDATA%\Programs\codegraph\codegraph.exe`, `%USERPROFILE%\.cargo\bin\codegraph.exe`, `%USERPROFILE%\.local\bin\codegraph{.exe,.cmd}`, `%USERPROFILE%\.pi\agent\bin\codegraph{.cmd,.exe}` → none present.
  - `npm.cmd list -g --depth=0` → lists only `corepack@0.37.0` and `npm@10.9.9` under `C:\Users\socia\AppData\Local\pi-node\current`.
  - Repo search for `codegraph` → appears only in `markdowns/automationjob_delegation_roadmap.md`.

### Subcommand Availability

| Command | Status | Sample Output | Exposes signatures? | Exposes visibility? | Exposes module dependencies? |
| --- | --- | --- | --- | --- | --- |
| `codegraph explore` | Unavailable | — | Unverified | Unverified | Unverified |
| `codegraph impact` | Unavailable | — | Unverified | Unverified | Unverified |
| `codegraph affected` | Unavailable | — | Unverified | Unverified | Unverified |
| `codegraph init` | Unavailable | — | Unverified | Unverified | Unverified |
| `codegraph sync` | Unavailable | — | Unverified | Unverified | Unverified |

## Implications for Later Phases

- **Phase 2.3 (Architecture checks)**: Because `codegraph` is unavailable, any check that would rely on CodeGraph must report `"unverified"` and require frontier review until `codegraph` is installed and re-probed.
- **Phase 3.1 (Per-worktree index)**: `.codegraph/` is not currently listed in `.gitignore`. Add `.codegraph/` when implementing Step 3.1.
