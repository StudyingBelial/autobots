#!/usr/bin/env bash

export PATH="$HOME/.local/bin:/usr/local/bin:$PATH"

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

to_wsl_path() {
    local input="$1"
    input="${input%$'\r'}"
    [[ -z "$input" ]] && return 0

    if [[ "$input" =~ ^[A-Za-z]:[/\\] ]]; then
        wslpath -u "$input"
    else
        printf '%s\n' "$input"
    fi
}

get_windows_host_ip() {
    local host_ip=""
    if command -v ip >/dev/null 2>&1; then
        host_ip="$(ip route show default 2>/dev/null | awk '{print $3; exit}')"
    fi
    if [[ -z "$host_ip" && -r /etc/resolv.conf ]]; then
        host_ip="$(awk '/^nameserver[[:space:]]+/ {print $2; exit}' /etc/resolv.conf)"
    fi
    printf '%s\n' "$host_ip"
}

resolve_auto_host() {
    local url="$1"
    if [[ "$url" == *"://auto:"* || "$url" == *"://auto/"* || "$url" =~ ://auto$ ]]; then
        local host_ip
        host_ip="$(get_windows_host_ip)"
        if [[ -n "$host_ip" ]]; then
            url="${url/"://auto:"/"://${host_ip}:"}"
            url="${url/"://auto/"/"://${host_ip}/"}"
            if [[ "$url" =~ ://auto$ ]]; then
                url="${url/"://auto"/"://${host_ip}"}"
            fi
        else
            printf 'ERROR: Could not auto-detect Windows host IP for URL: %s\n' "$url" >&2
            return 1
        fi
    fi
    printf '%s\n' "$url"
}

replace_loopback_with_host() {
    local url="$1"
    local host_ip="$2"
    [[ -z "$url" || -z "$host_ip" ]] && printf '%s\n' "$url" && return 0
    url="${url/"://127.0.0.1:"/"://${host_ip}:"}"
    url="${url/"://127.0.0.1/"/"://${host_ip}/"}"
    url="${url/"://localhost:"/"://${host_ip}:"}"
    url="${url/"://localhost/"/"://${host_ip}/"}"
    if [[ "$url" =~ ://(127\.0\.0\.1|localhost)$ ]]; then
        url="${url/"://127.0.0.1"/"://${host_ip}"}"
        url="${url/"://localhost"/"://${host_ip}"}"
    fi
    printf '%s\n' "$url"
}

find_config_file() {
    if [[ -n "${AUTOMATIONJOB_CONFIG:-}" ]]; then
        to_wsl_path "$AUTOMATIONJOB_CONFIG"
        return 0
    fi

    if [[ -f "$SCRIPT_DIR/config.json" ]]; then
        printf '%s\n' "$SCRIPT_DIR/config.json"
        return 0
    fi

    if command -v cmd.exe >/dev/null 2>&1 && command -v wslpath >/dev/null 2>&1; then
        local win_profile=""
        win_profile="$( (cd /mnt/c 2>/dev/null && cmd.exe /c "echo %USERPROFILE%" 2>/dev/null) | tr -d '\r' )"
        if [[ -n "$win_profile" && "$win_profile" != "%USERPROFILE%" ]]; then
            local wsl_profile
            wsl_profile="$(wslpath -u "$win_profile" 2>/dev/null || true)"
            if [[ -n "$wsl_profile" && -f "$wsl_profile/.automationjob/config.json" ]]; then
                printf '%s\n' "$wsl_profile/.automationjob/config.json"
                return 0
            fi
        fi
    fi

    if command -v wslvar >/dev/null 2>&1 && command -v wslpath >/dev/null 2>&1; then
        local wslvar_profile=""
        wslvar_profile="$(wslvar USERPROFILE 2>/dev/null | tr -d '\r' || true)"
        if [[ -n "$wslvar_profile" ]]; then
            local wsl_profile
            wsl_profile="$(wslpath -u "$wslvar_profile" 2>/dev/null || true)"
            if [[ -n "$wsl_profile" && -f "$wsl_profile/.automationjob/config.json" ]]; then
                printf '%s\n' "$wsl_profile/.automationjob/config.json"
                return 0
            fi
        fi
    fi

    if [[ -f "$HOME/.automationjob/config.json" ]]; then
        printf '%s\n' "$HOME/.automationjob/config.json"
        return 0
    fi

    return 1
}

CONFIG_FILE="$(find_config_file || true)"

if [[ -z "$CONFIG_FILE" || ! -f "$CONFIG_FILE" ]]; then
    echo "ERROR: Configuration file not found (.automationjob/config.json)." >&2
    echo "Run setup.bat on Windows first to create your configuration." >&2
    exit 1
fi

if ! command -v jq >/dev/null 2>&1; then
    echo "ERROR: jq is unavailable. Run setup.bat to install dependencies." >&2
    exit 1
fi

if ! jq -e . "$CONFIG_FILE" >/dev/null 2>&1; then
    echo "ERROR: Invalid JSON in configuration file: $CONFIG_FILE" >&2
    exit 1
fi

cfg_str() {
    local expr="$1"
    local default_val="${2:-}"
    local val
    val="$(jq -r "($expr) // empty" "$CONFIG_FILE")"
    val="${val%$'\r'}"
    if [[ -z "$val" ]]; then
        printf '%s\n' "$default_val"
    else
        printf '%s\n' "$val"
    fi
}

cfg_array() {
    local expr="$1"
    local -n _target="$2"
    shift 2
    local -a defaults=("$@")

    if jq -e "$expr | type == \"array\"" "$CONFIG_FILE" >/dev/null 2>&1; then
        mapfile -t _target < <(jq -r "$expr[]" "$CONFIG_FILE")
    else
        _target=("${defaults[@]}")
    fi
}

BASE_DIR="$(cd -- "$(dirname -- "$CONFIG_FILE")" && pwd)"

RAW_JOBS_DIR="$(cfg_str '.jobs_dir' "$BASE_DIR/jobs")"
JOBS_DIR="$(to_wsl_path "$RAW_JOBS_DIR")" || { echo "ERROR: Invalid jobs_dir in config." >&2; exit 1; }
JOBS_DIR="${JOBS_DIR%/}"
if [[ "${JOBS_DIR##*/}" != "jobs" ]]; then
    JOBS_DIR="$JOBS_DIR/jobs"
fi

LOGS_DIR="$BASE_DIR/logs"

AGENTS_DIR="$BASE_DIR/agents"

MODEL_STATUS="not_started"
RAW_MODEL_LOAD_BAT="$(cfg_str '.model_load_bat' '')"
MODEL_LOAD_BAT=""
if [[ -n "$RAW_MODEL_LOAD_BAT" ]]; then
    MODEL_LOAD_BAT="$(to_wsl_path "$RAW_MODEL_LOAD_BAT")" || { echo "ERROR: Invalid model_load_bat in config." >&2; exit 1; }
fi

MODEL_PROVIDER="$(cfg_str '.model_provider' 'local')"
MODEL_NAME="$(cfg_str '.model_name' '')"
MODEL_API="$(cfg_str '.model_api' 'openai-completions')"
MODEL_API_KEY="$(cfg_str '.model_api_key' 'local')"

RAW_MODEL_BASE_URL="$(cfg_str '.model_base_url' '')"
MODEL_BASE_URL=""
if [[ -n "$RAW_MODEL_BASE_URL" ]]; then
    MODEL_BASE_URL="$(resolve_auto_host "$RAW_MODEL_BASE_URL")" || exit 1
fi

RAW_MODEL_HEALTH_URL="$(cfg_str '.model_health_url' '')"
MODEL_HEALTH_URL=""
if [[ -n "$RAW_MODEL_HEALTH_URL" ]]; then
    MODEL_HEALTH_URL="$(resolve_auto_host "$RAW_MODEL_HEALTH_URL")" || exit 1
fi

MODEL_START_TIMEOUT="$(cfg_str '.model_start_timeout' '180')"
if ! [[ "$MODEL_START_TIMEOUT" =~ ^[0-9]+$ ]]; then
    echo "ERROR: model_start_timeout must be a non-negative integer (got '$MODEL_START_TIMEOUT')." >&2
    exit 1
fi

if [[ -z "$MODEL_NAME" ]]; then
    echo "ERROR: model_name is not set in $CONFIG_FILE" >&2
    exit 1
fi

mkdir -p "$BASE_DIR" "$JOBS_DIR" "$LOGS_DIR"

echo "Loaded configuration: $CONFIG_FILE"
echo "Model: $MODEL_PROVIDER / $MODEL_NAME"
[[ -n "$MODEL_BASE_URL" ]] && echo "Model endpoint: $MODEL_BASE_URL"
[[ -n "$MODEL_HEALTH_URL" ]] && echo "Model health URL: $MODEL_HEALTH_URL"

cfg_array '.pi_profiles.common.tools' PI_COMMON_TOOLS read bash edit write grep find ls
cfg_array '.pi_profiles.coding.tools' PI_CODING_TOOLS
cfg_array '.pi_profiles.research.tools' PI_RESEARCH_TOOLS web_search fetch_content get_search_content source_check
cfg_array '.pi_profiles.automation.tools' PI_AUTOMATION_TOOLS

cfg_array '.pi_profiles.common.extensions' PI_COMMON_EXTENSIONS
cfg_array '.pi_profiles.coding.extensions' PI_CODING_EXTENSIONS
cfg_array '.pi_profiles.research.extensions' PI_RESEARCH_EXTENSIONS
cfg_array '.pi_profiles.automation.extensions' PI_AUTOMATION_EXTENSIONS

cfg_array '.pi_profiles.common.skills' PI_COMMON_SKILLS
cfg_array '.pi_profiles.coding.skills' PI_CODING_SKILLS
cfg_array '.pi_profiles.research.skills' PI_RESEARCH_SKILLS
cfg_array '.pi_profiles.automation.skills' PI_AUTOMATION_SKILLS

sync_pi_models_json() {
    [[ -z "$MODEL_BASE_URL" ]] && return 0

    local pi_agent_dir="$HOME/.pi/agent"
    local models_file="$pi_agent_dir/models.json"
    mkdir -p "$pi_agent_dir"

    local tmp_file
    tmp_file="$(mktemp)"

    local base_json='{"$schema":"https://pi.dev/schemas/models.schema.json","providers":{}}'
    if [[ -f "$models_file" ]] && jq -e . "$models_file" >/dev/null 2>&1; then
        base_json="$(cat "$models_file")"
    fi

    printf '%s' "$base_json" | jq \
        --arg provider "$MODEL_PROVIDER" \
        --arg baseUrl "$MODEL_BASE_URL" \
        --arg api "$MODEL_API" \
        --arg apiKey "$MODEL_API_KEY" \
        --arg modelId "$MODEL_NAME" \
        '
        ."$schema" = (."$schema" // "https://pi.dev/schemas/models.schema.json") |
        .providers = (.providers // {}) |
        .providers[$provider] = {
            baseUrl: $baseUrl,
            api: $api,
            apiKey: $apiKey,
            models: [
                {
                    id: $modelId,
                    name: $modelId
                }
            ]
        }
        ' > "$tmp_file"

    if [[ ! -f "$models_file" ]] || ! cmp -s "$tmp_file" "$models_file"; then
        mv "$tmp_file" "$models_file"
        printf 'Synced Pi provider config: %s\n' "$models_file"
    else
        rm -f "$tmp_file"
    fi
}

sync_pi_models_json || exit 1

probe_model_health() {
    local primary_url="$1"
    if curl -fsS --max-time 2 "$primary_url" >/dev/null 2>&1; then
        return 0
    fi

    if [[ "$primary_url" =~ ^https?://(127\.0\.0\.1|localhost)(:|/|$) ]]; then
        local host_ip
        host_ip="$(get_windows_host_ip)"
        if [[ -n "$host_ip" ]]; then
            local fallback_health
            fallback_health="$(replace_loopback_with_host "$primary_url" "$host_ip")"
            if [[ "$fallback_health" != "$primary_url" ]] && curl -fsS --max-time 2 "$fallback_health" >/dev/null 2>&1; then
                MODEL_HEALTH_URL="$fallback_health"
                MODEL_BASE_URL="$(replace_loopback_with_host "$MODEL_BASE_URL" "$host_ip")"
                sync_pi_models_json || return 1
                printf '\nDetected local model host IP: %s\n' "$host_ip"
                return 0
            fi
        fi
    fi

    return 1
}

start_model() {
    printf '\n=== MODEL INITIALIZATION ===\n'

    if [[ -z "$MODEL_HEALTH_URL" ]]; then
        MODEL_STATUS="health_check_skipped"
        printf 'No model_health_url configured; skipping health check.\n'
        return 0
    fi

    command -v curl >/dev/null 2>&1 ||
        { printf 'ERROR: curl is unavailable.\n' >&2; return 1; }

    if probe_model_health "$MODEL_HEALTH_URL"; then
        MODEL_STATUS="already_running"
        printf 'Model server already running at %s\n' "$MODEL_BASE_URL"
        return 0
    fi

    if [[ -z "$MODEL_LOAD_BAT" ]]; then
        printf 'ERROR: Model server is not reachable at %s\n' "$MODEL_HEALTH_URL" >&2
        printf 'No model_load_bat is configured in %s.\n' "$CONFIG_FILE" >&2
        printf 'Start your model server manually or set model_load_bat via setup.bat.\n' >&2
        return 1
    fi

    [[ -f "$MODEL_LOAD_BAT" ]] ||
        { printf 'ERROR: Model loader not found: %s\n' "$MODEL_LOAD_BAT" >&2; return 1; }

    local windows_bat
    windows_bat="$(wslpath -w "$MODEL_LOAD_BAT")" ||
        { printf 'ERROR: Cannot resolve Windows batch path.\n' >&2; return 1; }

    local win_bat_dir
    win_bat_dir="$(wslpath -w "$(dirname "$MODEL_LOAD_BAT")")" ||
        { printf 'ERROR: Cannot resolve model loader directory.\n' >&2; return 1; }

    command -v powershell.exe >/dev/null 2>&1 ||
        { printf 'ERROR: powershell.exe is unavailable.\n' >&2; return 1; }

    printf 'Launching Windows model loader in visible terminal: %s\n' "$windows_bat"

    if ! (
        cd /mnt/c 2>/dev/null || true
        WSLENV="MODEL_BAT_WIN:MODEL_DIR_WIN" \
        MODEL_BAT_WIN="$windows_bat" \
        MODEL_DIR_WIN="$win_bat_dir" \
            powershell.exe -NoProfile -Command 'Start-Process -FilePath "cmd.exe" -ArgumentList @("/k", "call", "`"$env:MODEL_BAT_WIN`"") -WorkingDirectory $env:MODEL_DIR_WIN'
    ); then
        printf 'ERROR: Failed to launch visible model loader terminal.\n' >&2
        return 1
    fi

    printf 'Waiting for model server'

    local elapsed=0

    while (( elapsed < MODEL_START_TIMEOUT )); do
        if probe_model_health "$MODEL_HEALTH_URL"; then
            MODEL_STATUS="started_by_orchestrator"
            printf '\nModel server ready at %s\n' "$MODEL_BASE_URL"
            return 0
        fi

        printf '.'
        sleep 2
        elapsed=$((elapsed + 2))
    done

    printf '\nERROR: Model startup timed out after %ds.\n' "$MODEL_START_TIMEOUT" >&2
    return 1
}

start_model || exit 1

PACKAGED_AGENTS_DIR="$SCRIPT_DIR/agents"

agent_summary_line() {
    local dir="$1"
    local md="$dir/AGENTS.md"
    [[ -f "$md" ]] || return 0

    local line=""
    while IFS= read -r line || [[ -n "$line" ]]; do
        line="${line%$'\r'}"
        line="${line#"${line%%[![:space:]]*}"}"
        line="${line%"${line##*[![:space:]]}"}"
        [[ -z "$line" || "$line" == "---" ]] && continue
        if [[ "$line" =~ ^#+[[:space:]]*(.+)$ ]]; then
            line="${BASH_REMATCH[1]}"
        fi
        if (( ${#line} > 72 )); then
            line="${line:0:69}..."
        fi
        printf '%s' "$line"
        return 0
    done < "$md"
}

format_agent_info() {
    local dir="$1"
    local name="${dir##*/}"
    local -a tags=()
    [[ -f "$dir/AGENTS.md" ]] && tags+=("AGENTS.md") || tags+=("no AGENTS.md")
    [[ -d "$dir/skills" ]] && tags+=("skills")
    [[ -d "$PACKAGED_AGENTS_DIR/$name" ]] && tags+=("default")

    local tag_str
    tag_str="$(IFS=,; printf '%s' "${tags[*]}")"
    tag_str="${tag_str//,/, }"

    local summary
    summary="$(agent_summary_line "$dir")"
    if [[ -n "$summary" ]]; then
        printf '%s [%s] - %s' "$name" "$tag_str" "$summary"
    else
        printf '%s [%s]' "$name" "$tag_str"
    fi
}

declare -a PACKAGED_AGENTS=()
if [[ -d "$PACKAGED_AGENTS_DIR" ]]; then
    mapfile -t PACKAGED_AGENTS < <(
        find "$PACKAGED_AGENTS_DIR" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort
    )
fi

echo
echo "=== DEFAULT PACKAGED AGENTS ==="
if (( ${#PACKAGED_AGENTS[@]} == 0 )); then
    echo "  (none found in $PACKAGED_AGENTS_DIR)"
else
    for i in "${!PACKAGED_AGENTS[@]}"; do
        printf "  %d) %s\n" "$((i + 1))" "$(format_agent_info "$PACKAGED_AGENTS_DIR/${PACKAGED_AGENTS[$i]}")"
    done
fi

mkdir -p "$AGENTS_DIR"
mapfile -t AGENTS < <(
    find "$AGENTS_DIR" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort
)

if (( ${#AGENTS[@]} == 0 && ${#PACKAGED_AGENTS[@]} > 0 )); then
    echo
    echo "Configured agents_dir ($AGENTS_DIR) is empty; copying packaged defaults..."
    for pkg in "${PACKAGED_AGENTS[@]}"; do
        if [[ ! -e "$AGENTS_DIR/$pkg" ]]; then
            cp -r "$PACKAGED_AGENTS_DIR/$pkg" "$AGENTS_DIR/$pkg"
            echo "  Copied default agent: $pkg"
        fi
    done
    mapfile -t AGENTS < <(
        find "$AGENTS_DIR" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort
    )
fi

if (( ${#AGENTS[@]} == 0 )); then
    echo "ERROR: No agent directories found in $AGENTS_DIR."
    echo "Add agent folders to $PACKAGED_AGENTS_DIR or $AGENTS_DIR (each with an AGENTS.md file)."
    exit 1
fi

echo
echo "=== SELECT AGENT ==="
echo "Agents directory: $AGENTS_DIR"

for i in "${!AGENTS[@]}"; do
    printf "%d) %s\n" "$((i + 1))" "$(format_agent_info "$AGENTS_DIR/${AGENTS[$i]}")"
done

read -rp "Select agent: " AGENT_CHOICE

if ! [[ "$AGENT_CHOICE" =~ ^[0-9]+$ ]] ||
   (( AGENT_CHOICE < 1 || AGENT_CHOICE > ${#AGENTS[@]} )); then
    echo "ERROR: Invalid agent selection."
    exit 1
fi

AGENT_NAME="${AGENTS[$((AGENT_CHOICE - 1))]}"
AGENT_DIR="$AGENTS_DIR/$AGENT_NAME"

echo
read -rp "Enter job name: " JOB_NAME

if ! [[ "$JOB_NAME" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
    echo "ERROR: Invalid job name. Use letters, numbers, dots, underscores or hyphens."
    exit 1
fi

JOB_DIR="$JOBS_DIR/$JOB_NAME"

if [[ ! -d "$JOB_DIR" ]]; then
    echo "ERROR: Job directory does not exist: $JOB_DIR"
    exit 1
fi

echo
echo "=== JOB TYPE ==="
echo "1) Coding"
echo "2) Research"
echo "3) Automation"

read -rp "Select job type: " TYPE_CHOICE

case "$TYPE_CHOICE" in
    1) JOB_TYPE="coding" ;;
    2) JOB_TYPE="research" ;;
    3) JOB_TYPE="automation" ;;
    *)
        echo "ERROR: Invalid job type."
        exit 1
        ;;
esac

echo
echo "=== JOB CONFIGURATION ==="
echo "Agent:    $AGENT_NAME"
echo "Job:      $JOB_NAME"
echo "Type:     $JOB_TYPE"
echo "Location: $JOB_DIR"

PI_ACTIVE_TOOLS=("${PI_COMMON_TOOLS[@]}")
PI_ACTIVE_EXTENSIONS=("${PI_COMMON_EXTENSIONS[@]}")
PI_ACTIVE_SKILLS=("${PI_COMMON_SKILLS[@]}")

case "$JOB_TYPE" in
    coding)
        PI_ACTIVE_TOOLS+=("${PI_CODING_TOOLS[@]}")
        PI_ACTIVE_EXTENSIONS+=("${PI_CODING_EXTENSIONS[@]}")
        PI_ACTIVE_SKILLS+=("${PI_CODING_SKILLS[@]}")
        ;;
    research)
        PI_ACTIVE_TOOLS+=("${PI_RESEARCH_TOOLS[@]}")
        PI_ACTIVE_EXTENSIONS+=("${PI_RESEARCH_EXTENSIONS[@]}")
        PI_ACTIVE_SKILLS+=("${PI_RESEARCH_SKILLS[@]}")
        ;;
    automation)
        PI_ACTIVE_TOOLS+=("${PI_AUTOMATION_TOOLS[@]}")
        PI_ACTIVE_EXTENSIONS+=("${PI_AUTOMATION_EXTENSIONS[@]}")
        PI_ACTIVE_SKILLS+=("${PI_AUTOMATION_SKILLS[@]}")
        ;;
    *)
        echo "ERROR: Unknown job type: $JOB_TYPE"
        exit 1
        ;;
esac

PI_TOOLS_CSV="$(IFS=,; printf '%s' "${PI_ACTIVE_TOOLS[*]}")"

echo
echo "=== PI CAPABILITY PROFILE ==="
echo "Job type: $JOB_TYPE"
echo "Tools: $PI_TOOLS_CSV"
echo "Extensions: ${#PI_ACTIVE_EXTENSIONS[@]}"
echo "Skills: ${#PI_ACTIVE_SKILLS[@]}"

PROJECT_DIR_FILE="$JOB_DIR/project_dir.txt"

if [[ ! -f "$PROJECT_DIR_FILE" ]]; then
    echo "ERROR: Missing project_dir.txt in $JOB_DIR"
    exit 1
fi

WINDOWS_PROJECT_DIR="$(<"$PROJECT_DIR_FILE")"
WINDOWS_PROJECT_DIR="${WINDOWS_PROJECT_DIR%$'\r'}"

if [[ -z "$WINDOWS_PROJECT_DIR" ]]; then
    echo "ERROR: project_dir.txt is empty."
    exit 1
fi

PROJECT_DIR="$(wslpath -u "$WINDOWS_PROJECT_DIR")" || {
    echo "ERROR: Could not convert project directory path."
    exit 1
}

if [[ ! -d "$PROJECT_DIR" ]]; then
    echo "ERROR: Project directory does not exist: $PROJECT_DIR"
    exit 1
fi

PROJECT_DIR="$(realpath -e "$PROJECT_DIR")"

echo
echo "=== PROJECT DIRECTORY ==="
echo "$PROJECT_DIR"

if ! command -v git >/dev/null 2>&1; then
    echo "ERROR: git is unavailable. Run setup.bat to install dependencies." >&2
    exit 1
fi

if [[ "$(git -C "$PROJECT_DIR" rev-parse --is-inside-work-tree 2>/dev/null)" != "true" ]]; then
    echo "ERROR: Project directory is not a git repository: $PROJECT_DIR" >&2
    exit 1
fi

GIT_CDUP="$(git -C "$PROJECT_DIR" rev-parse --show-cdup 2>/dev/null)" || {
    echo "ERROR: Could not resolve git repository root for: $PROJECT_DIR" >&2
    exit 1
}

if [[ -n "$GIT_CDUP" ]]; then
    GIT_TOP="$(git -C "$PROJECT_DIR" rev-parse --show-toplevel 2>/dev/null || true)"
    echo "ERROR: Project directory must be the top-level git repository root." >&2
    [[ -n "$GIT_TOP" ]] && echo "Expected: $GIT_TOP" >&2
    echo "Got:      $PROJECT_DIR" >&2
    exit 1
fi

GIT_TOP="$PROJECT_DIR"

BASE_BRANCH="$(git -C "$PROJECT_DIR" symbolic-ref --quiet --short HEAD 2>/dev/null)" || {
    echo "ERROR: Repository HEAD is detached. Check out a branch before running." >&2
    exit 1
}

if [[ -z "$BASE_BRANCH" ]]; then
    echo "ERROR: Could not determine current git branch." >&2
    exit 1
fi

if [[ -n "$(git -C "$PROJECT_DIR" status --porcelain)" ]]; then
    echo "ERROR: Working tree has uncommitted changes. Clean or commit them before running." >&2
    exit 1
fi

echo
echo "=== GIT VERIFICATION ==="
echo "Repository root: $GIT_TOP"
echo "Base branch:     $BASE_BRANCH"

EXECUTION_ORDER="$JOB_DIR/execution_order.sh"

if [[ ! -f "$EXECUTION_ORDER" ]]; then
    echo "ERROR: Missing execution_order.sh in $JOB_DIR"
    exit 1
fi

declare -a EXECUTION_PLAN=()
declare -A SEEN_STAGES=()
declare -A INCLUDED_TASKS=()
declare -A TASK_WRITE_DIRS=()

while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%$'\r'}"
    line="${line%%#*}"
    line="${line#"${line%%[![:space:]]*}"}"
    line="${line%"${line##*[![:space:]]}"}"

    [[ -z "$line" ]] && continue

    if [[ ! "$line" =~ ^(\./(0|[1-9][0-9]*)|[A-Za-z0-9._/-]+\.sh)$ ]] ||
       [[ "$line" == *".."* ]]; then
        echo "ERROR: Invalid execution stage: $line"
        exit 1
    fi

    if [[ -n "${SEEN_STAGES[$line]:-}" ]]; then
        echo "ERROR: Duplicate execution stage: $line"
        exit 1
    fi

    SEEN_STAGES["$line"]=1

    if [[ "$line" == ./* ]]; then
        TASK_NUMBER="${line#./}"
        TASK_DIR="$JOB_DIR/$TASK_NUMBER"

        if [[ ! -d "$TASK_DIR" ]]; then
            echo "ERROR: Task directory missing: $TASK_DIR"
            exit 1
        fi

        if [[ ! -f "$TASK_DIR/instructions.txt" ]]; then
            echo "ERROR: Missing instructions.txt in $TASK_DIR"
            exit 1
        fi

        PERMISSION_FILE="$TASK_DIR/write_permission.txt"

        if [[ ! -f "$PERMISSION_FILE" ]]; then
            echo "ERROR: Missing write_permission.txt in $TASK_DIR"
            exit 1
        fi

        mapfile -t PERMISSION_LINES < "$PERMISSION_FILE"

        if (( ${#PERMISSION_LINES[@]} != 1 )); then
            echo "ERROR: write_permission.txt must contain exactly one path."
            exit 1
        fi

        WRITE_REL="${PERMISSION_LINES[0]}"
        WRITE_REL="${WRITE_REL%$'\r'}"

        if [[ -z "$WRITE_REL" ]]; then
            echo "ERROR: Write permission path is empty."
            exit 1
        fi

        if [[ "$WRITE_REL" != "." &&
              ( "$WRITE_REL" == /* ||
                "$WRITE_REL" == *\\* ||
                "$WRITE_REL" == *".."* ) ]]; then
            echo "ERROR: Invalid write permission path: $WRITE_REL"
            exit 1
        fi

        if [[ "$WRITE_REL" == "." ]]; then
            WRITE_ABS="$PROJECT_DIR"
        else
            WRITE_ABS="$(realpath -e "$PROJECT_DIR/$WRITE_REL")" || {
                echo "ERROR: Write permission directory does not exist: $WRITE_REL"
                exit 1
            }
        fi

        if [[ "$WRITE_ABS" != "$PROJECT_DIR" &&
              "$WRITE_ABS" != "$PROJECT_DIR/"* ]]; then
            echo "ERROR: Write permission escapes the project directory."
            exit 1
        fi

        if [[ ! -d "$WRITE_ABS" ]]; then
            echo "ERROR: Write permission must point to a directory."
            exit 1
        fi

        TASK_WRITE_DIRS["$TASK_NUMBER"]="$WRITE_ABS"
        INCLUDED_TASKS["$TASK_NUMBER"]=1
    else
        STAGE_FILE="$JOB_DIR/$line"

        if [[ ! -f "$STAGE_FILE" ]]; then
            echo "ERROR: Script missing: $STAGE_FILE"
            exit 1
        fi

        RESOLVED_STAGE="$(realpath -e "$STAGE_FILE")"
        RESOLVED_JOB="$(realpath -e "$JOB_DIR")"

        if [[ "$RESOLVED_STAGE" != "$RESOLVED_JOB/"* ]]; then
            echo "ERROR: Script escapes the job directory: $line"
            exit 1
        fi

        if ! bash -n "$STAGE_FILE"; then
            echo "ERROR: Bash syntax error in $line"
            exit 1
        fi
    fi

    EXECUTION_PLAN+=("$line")
done < "$EXECUTION_ORDER"

for TASK_DIR in "$JOB_DIR"/*; do
    [[ -d "$TASK_DIR" ]] || continue

    TASK_NUMBER="${TASK_DIR##*/}"

    if [[ "$TASK_NUMBER" =~ ^(0|[1-9][0-9]*)$ ]]; then
        if [[ -z "${INCLUDED_TASKS[$TASK_NUMBER]:-}" ]]; then
            echo "ERROR: Task $TASK_NUMBER is missing from execution_order.sh"
            exit 1
        fi
    fi
done

if (( ${#EXECUTION_PLAN[@]} == 0 )); then
    echo "ERROR: Execution order is empty."
    exit 1
fi

echo
echo "=== VALIDATED EXECUTION ORDER ==="

for i in "${!EXECUTION_PLAN[@]}"; do
    printf "%d. %s\n" "$((i + 1))" "${EXECUTION_PLAN[$i]}"
done

echo
echo "=== TASK WRITE PERMISSIONS ==="

for task in "${!TASK_WRITE_DIRS[@]}"; do
    echo "Task $task: ${TASK_WRITE_DIRS[$task]}"
done

echo
echo "Execution order and permissions validated successfully."

RUN_DATE="$(date +%Y/%m/%d)"
RUN_PARENT="$LOGS_DIR/$RUN_DATE/$JOB_NAME"

mkdir -p "$RUN_PARENT"

RUN_NUMBER=1

while ! mkdir "$RUN_PARENT/$RUN_NUMBER" 2>/dev/null; do
    RUN_NUMBER=$((RUN_NUMBER + 1))
done

RUN_LOG_DIR="$RUN_PARENT/$RUN_NUMBER"
HANDOFF_ID="${JOB_NAME}_${RUN_NUMBER}"
HANDOFFS_DIR="$PROJECT_DIR/hand off"
HANDOFF_LOG_DIR="$RUN_LOG_DIR/hand off"
HANDOFF_FILE="$HANDOFFS_DIR/${HANDOFF_ID}.md"
HANDOFF_LOG_FILE="$HANDOFF_LOG_DIR/${HANDOFF_ID}.md"

mkdir -p "$RUN_LOG_DIR/tasks" "$RUN_LOG_DIR/stages"

exec > >(tee -a "$RUN_LOG_DIR/orchestration.log") 2>&1

JOB_BRANCH="job/${JOB_NAME}/run-${RUN_NUMBER}"
if ! git check-ref-format --branch "$JOB_BRANCH" >/dev/null 2>&1; then
    JOB_BRANCH="job/run-${RUN_NUMBER}-$(date +%Y%m%d%H%M%S)"
fi

if git -C "$PROJECT_DIR" show-ref --verify --quiet "refs/heads/$JOB_BRANCH"; then
    JOB_BRANCH="${JOB_BRANCH}-$(date +%Y%m%d%H%M%S)"
fi

if ! git -C "$PROJECT_DIR" checkout -b "$JOB_BRANCH" "$BASE_BRANCH"; then
    echo "ERROR: Failed to create and switch to branch '$JOB_BRANCH' from '$BASE_BRANCH'." >&2
    exit 1
fi

cat > "$RUN_LOG_DIR/metadata.txt" <<EOF
Run date:       $(date '+%Y-%m-%d')
Run time:       $(date '+%H:%M:%S')
Job ID:         $RUN_NUMBER
Run number:     $RUN_NUMBER
Job name:       $JOB_NAME
Job type:       $JOB_TYPE
Agent:          $AGENT_NAME
Project:        $PROJECT_DIR
Base branch:    $BASE_BRANCH
Job branch:     $JOB_BRANCH
Model:          $MODEL_NAME
Model endpoint: $MODEL_BASE_URL
Model status:   $MODEL_STATUS
Handoff file:   $HANDOFF_FILE
Handoff copy:   $HANDOFF_LOG_FILE
EOF

echo
echo "=== RUN INITIALIZED ==="
echo "Run number:  $RUN_NUMBER"
echo "Base branch: $BASE_BRANCH"
echo "Job branch:  $JOB_BRANCH"
echo "Log directory: $RUN_LOG_DIR"
echo "Execution plan:"
printf '  %s\n' "${EXECUTION_PLAN[@]}"

STAGE_FAILURES=0

run_script_stage() {
    local stage="$1"
    local stage_name="${stage%.sh}"
    stage_name="${stage_name//\//_}"

    local stage_log_dir="$RUN_LOG_DIR/stages/$stage_name"
    local stage_file="$JOB_DIR/$stage"

    mkdir -p "$stage_log_dir"

    echo
    echo "=========================================="
    echo "RUNNING SCRIPT: $stage"
    echo "=========================================="

    (
        cd "$PROJECT_DIR" || exit 1

        export JOB_DIR PROJECT_DIR RUN_LOG_DIR BASE_BRANCH JOB_BRANCH JOB_NAME RUN_NUMBER HANDOFF_ID HANDOFFS_DIR HANDOFF_FILE HANDOFF_LOG_DIR HANDOFF_LOG_FILE
        bash "$stage_file"
    ) > "$stage_log_dir/stdout.log" 2> "$stage_log_dir/stderr.log"

    local result=$?

    if (( result == 0 )); then
        echo "SUCCESS: $stage"
        printf 'success\n' > "$stage_log_dir/status.txt"
    else
        echo "FAILED: $stage (exit code $result)"
        printf 'failed: %s\n' "$result" > "$stage_log_dir/status.txt"
        STAGE_FAILURES=$((STAGE_FAILURES + 1))
    fi

    return "$result"
}

run_pi_task() {
    local task_number="$1"
    local task_dir="$JOB_DIR/$task_number"
    local task_log_dir="$RUN_LOG_DIR/tasks/$task_number"
    local task_write_dir="${TASK_WRITE_DIRS[$task_number]:-}"

    mkdir -p "$task_log_dir/session" "$task_log_dir/web-search-cache"

    echo
    echo "=========================================="
    echo "RUNNING PI TASK: $task_number"
    echo "Agent: $AGENT_NAME"
    echo "Branch: $JOB_BRANCH"
    echo "=========================================="

    if ! command -v bwrap >/dev/null 2>&1; then
        echo "FAILED: Bubblewrap is not available."
        printf 'failed: bwrap unavailable\n' > "$task_log_dir/status.txt"
        STAGE_FAILURES=$((STAGE_FAILURES + 1))
        return 1
    fi

    if [[ -z "$task_write_dir" || ! -d "$task_write_dir" ]]; then
        echo "FAILED: No valid writable directory for task $task_number."
        printf 'failed: invalid writable directory\n' > "$task_log_dir/status.txt"
        STAGE_FAILURES=$((STAGE_FAILURES + 1))
        return 1
    fi

    local task_prompt
    task_prompt="$(cat "$task_dir/instructions.txt")" || {
        echo "FAILED: Could not read instructions for task $task_number."
        printf 'failed: cannot read instructions\n' > "$task_log_dir/status.txt"
        STAGE_FAILURES=$((STAGE_FAILURES + 1))
        return 1
    }

    if [[ -z "${task_prompt//[[:space:]]/}" ]]; then
        echo "FAILED: Task $task_number has empty instructions."
        printf 'failed: empty instructions\n' > "$task_log_dir/status.txt"
        STAGE_FAILURES=$((STAGE_FAILURES + 1))
        return 1
    fi

    echo "Project access: read-only except for the task's permitted directory."
    echo "Writable project directory: $task_write_dir"
    echo "Writable task logs: $task_log_dir"

    local pi_agent_dir="$HOME/.pi/agent"
    local pi_agent_state_dir="$RUN_LOG_DIR/pi-agent-state"

    mkdir -p "$pi_agent_state_dir"

    while IFS= read -r -d '' entry; do
        local entry_name="${entry##*/}"
        local destination="$pi_agent_state_dir/$entry_name"

        if [[ -d "$entry" && ! -L "$entry" ]]; then
            case "$entry_name" in
                sessions|web-search-cache)
                    mkdir -p "$destination"
                    ;;
                *)
                    if [[ ! -e "$destination" && ! -L "$destination" ]]; then
                        ln -s "/tmp/pi-agent-ro/$entry_name" "$destination"
                    fi
                    ;;
            esac
        elif [[ -f "$entry" && ! -L "$entry" ]]; then
            if [[ ! -e "$destination" || -L "$destination" ]]; then
                rm -f "$destination"
                cp -p "$entry" "$destination"
            fi
        fi
    done < <(find "$pi_agent_dir" -mindepth 1 -maxdepth 1 -print0)

    local -a pi_args=(
        --agent-dir "$pi_agent_dir"
        --provider "$MODEL_PROVIDER"
        --model "$MODEL_NAME"
    )

    if [[ -f "$AGENT_DIR/AGENTS.md" ]]; then
        pi_args+=(--append-system-prompt "$AGENT_DIR/AGENTS.md")
    else
        echo "WARNING: AGENTS.md not found in $AGENT_DIR; running without appended system prompt."
    fi

    pi_args+=(
        --session-dir "$task_log_dir/session"
        --mode json
        --print
        "$task_prompt"
    )

    local result=0

    if (
        bwrap \
            --ro-bind / / \
            --dev /dev \
            --proc /proc \
            --tmpfs /tmp \
            --dir /tmp/pi-agent-ro \
            --ro-bind "$pi_agent_dir" /tmp/pi-agent-ro \
            --bind "$pi_agent_state_dir" "$pi_agent_dir" \
            --bind "$task_write_dir" "$task_write_dir" \
            --bind "$task_log_dir" "$task_log_dir" \
            --chdir "$PROJECT_DIR" \
            --setenv HOME "$HOME" \
            --setenv PATH "$PATH" \
            --setenv TMPDIR /tmp \
            --setenv PI_CODING_AGENT_DIR "$pi_agent_dir" \
            --setenv PI_WEB_ACCESS_CACHE_ROOT "$task_log_dir/web-search-cache" \
            -- \
            pi "${pi_args[@]}"
    ) > "$task_log_dir/events.jsonl" 2> "$task_log_dir/stderr.log"; then
        result=0
    else
        result=$?
    fi

    if (( result == 0 )); then
        echo "SUCCESS: Pi task $task_number"
        printf 'success\n' > "$task_log_dir/status.txt"
        return 0
    else
        echo "FAILED: Pi task $task_number (exit code $result)"
        printf 'failed: %s\n' "$result" > "$task_log_dir/status.txt"
        STAGE_FAILURES=$((STAGE_FAILURES + 1))
        return 1
    fi
}

if ! command -v pi >/dev/null 2>&1; then
    echo "ERROR: Pi is not available in PATH."
    exit 1
fi

if ! command -v bwrap >/dev/null 2>&1; then
    echo "ERROR: Bubblewrap is not available in PATH."
    exit 1
fi

ABORT_IMPLEMENTATION=0

for stage in "${EXECUTION_PLAN[@]}"; do
    if [[ "$stage" == ./* ]]; then
        if (( ABORT_IMPLEMENTATION )); then
            task_number="${stage#./}"
            task_log_dir="$RUN_LOG_DIR/tasks/$task_number"
            mkdir -p "$task_log_dir"
            echo "SKIPPED: Task $task_number (an earlier stage failed)."
            printf 'skipped: earlier stage failed\n' > "$task_log_dir/status.txt"
            continue
        fi

        if ! run_pi_task "${stage#./}"; then
            ABORT_IMPLEMENTATION=1
        fi
    else
        case "$stage" in
            setup.sh)
                if ! run_script_stage "$stage"; then
                    ABORT_IMPLEMENTATION=1
                fi
                ;;
            test.sh)
                if (( ABORT_IMPLEMENTATION )); then
                    stage_log_dir="$RUN_LOG_DIR/stages/test"
                    mkdir -p "$stage_log_dir"
                    echo "SKIPPED: test.sh (setup or implementation failed)."
                    printf 'skipped: setup or implementation failed\n' > "$stage_log_dir/status.txt"
                else
                    run_script_stage "$stage" || true
                fi
                ;;
            cleanup.sh|handoff.sh)
                run_script_stage "$stage" || true
                ;;
            *)
                run_script_stage "$stage" || true
                ;;
        esac
    fi
done

finalize_handoff() {
    mkdir -p "$HANDOFFS_DIR" "$HANDOFF_LOG_DIR"

    if [[ ! -s "$HANDOFF_FILE" ]]; then
        {
            printf '# Handoff: %s (ID: %s)\n\n' "$JOB_NAME" "$RUN_NUMBER"
            printf '- Job name: %s\n' "$JOB_NAME"
            printf '- Job ID: %s\n' "$RUN_NUMBER"
            printf '- Job type: %s\n' "$JOB_TYPE"
            printf '- Agent: %s\n' "$AGENT_NAME"
            printf '- Project: %s\n' "$PROJECT_DIR"
            printf '- Base branch: %s\n' "$BASE_BRANCH"
            printf '- Job branch: %s\n' "$JOB_BRANCH"
            printf '- Model: %s\n' "$MODEL_NAME"
            printf '- Model endpoint: %s\n' "$MODEL_BASE_URL"
            printf '- Failed stages: %s\n' "$STAGE_FAILURES"
            printf '- Log directory: %s\n' "$RUN_LOG_DIR"
            printf '\n## Execution Status\n\n'
            for stage in "${EXECUTION_PLAN[@]}"; do
                if [[ "$stage" == ./* ]]; then
                    local tnum="${stage#./}"
                    local tstatus="unknown"
                    [[ -f "$RUN_LOG_DIR/tasks/$tnum/status.txt" ]] && tstatus="$(<"$RUN_LOG_DIR/tasks/$tnum/status.txt")"
                    printf -- '- Task %s: %s\n' "$tnum" "$tstatus"
                else
                    local sname="${stage%.sh}"
                    sname="${sname//\//_}"
                    local sstatus="unknown"
                    [[ -f "$RUN_LOG_DIR/stages/$sname/status.txt" ]] && sstatus="$(<"$RUN_LOG_DIR/stages/$sname/status.txt")"
                    printf -- '- Stage %s: %s\n' "$stage" "$sstatus"
                fi
            done

            if [[ -s "$RUN_LOG_DIR/stages/handoff/stdout.log" ]]; then
                printf '\n## Handoff Stage Output\n\n'
                cat "$RUN_LOG_DIR/stages/handoff/stdout.log"
                printf '\n'
            fi
        } > "$HANDOFF_FILE"
    fi

    cp -f "$HANDOFF_FILE" "$HANDOFF_LOG_FILE"

    while IFS= read -r -d '' entry; do
        local entry_base="${entry##*/}"
        if [[ "$entry_base" != "${HANDOFF_ID}.md" ]]; then
            cp -rf "$entry" "$HANDOFF_LOG_DIR/$entry_base"
        fi
    done < <(find "$HANDOFFS_DIR" -mindepth 1 -maxdepth 1 \( -name "*${HANDOFF_ID}*" -o -name "*${JOB_NAME}*${RUN_NUMBER}*" \) -print0 2>/dev/null)
}

finalize_handoff

echo
echo "=========================================="
echo "JOB EXECUTION FINISHED"
echo "=========================================="
echo "Job: $JOB_NAME"
echo "Job ID: $RUN_NUMBER"
echo "Run: $RUN_NUMBER"
echo "Base branch: $BASE_BRANCH"
echo "Job branch: $JOB_BRANCH"
echo "Failed stages: $STAGE_FAILURES"
echo "Logs: $RUN_LOG_DIR"
echo "Handoff: $HANDOFF_FILE"
echo "Handoff copy: $HANDOFF_LOG_FILE"

if (( STAGE_FAILURES > 0 )); then
    echo "RESULT: COMPLETED WITH FAILURES"
    exit 1
else
    echo "RESULT: SUCCESS"
    exit 0
fi
