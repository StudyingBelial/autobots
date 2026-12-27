#!/usr/bin/env bash
set -euo pipefail

MODE="${1:-}"
CONFIG_FILE="${2:-}"

resolve_auto_host() {
    local url="$1"
    if [[ "$url" == *"://auto:"* || "$url" == *"://auto/"* || "$url" =~ ://auto$ ]]; then
        local host_ip=""
        if command -v ip >/dev/null 2>&1; then
            host_ip="$(ip route show default 2>/dev/null | awk '{print $3; exit}')"
        fi
        if [[ -z "$host_ip" && -r /etc/resolv.conf ]]; then
            host_ip="$(awk '/^nameserver[[:space:]]+/ {print $2; exit}' /etc/resolv.conf)"
        fi
        if [[ -n "$host_ip" ]]; then
            url="${url/"://auto:"/"://${host_ip}:"}"
            url="${url/"://auto/"/"://${host_ip}/"}"
            if [[ "$url" =~ ://auto$ ]]; then
                url="${url/"://auto"/"://${host_ip}"}"
            fi
        fi
    fi
    printf '%s\n' "$url"
}

has_linux_cmd() {
    local cmd="$1"
    local cmd_path
    cmd_path="$(command -v "$cmd" 2>/dev/null || true)"
    [[ -n "$cmd_path" && "$cmd_path" != /mnt/* ]]
}

node_meets_min_version() {
    has_linux_cmd node || return 1
    node -e 'const [maj,min,pat] = process.versions.node.split(".").map(Number); process.exit(maj > 22 || (maj === 22 && (min > 19 || (min === 19 && pat >= 0))) ? 0 : 1)' >/dev/null 2>&1
}

install_node_and_npm() {
    export DEBIAN_FRONTEND=noninteractive

    if has_linux_cmd node && has_linux_cmd npm && node_meets_min_version; then
        echo "Node.js $(node --version) and npm $(npm --version) are already installed."
        return 0
    fi

    echo "Configuring NodeSource repository for latest LTS Node.js..."
    curl -fsSL https://deb.nodesource.com/setup_lts.x | bash -

    if dpkg -s npm >/dev/null 2>&1; then
        apt-get purge -y npm
    fi

    echo "Installing Node.js and npm..."
    apt-get install -y --no-install-recommends nodejs

    hash -r

    if ! has_linux_cmd node || ! has_linux_cmd npm; then
        echo "ERROR: Linux node or npm is missing after installation." >&2
        return 1
    fi

    if ! node_meets_min_version; then
        echo "ERROR: Installed Node.js ($(node --version)) is older than 22.19.0." >&2
        return 1
    fi

    echo "Installed Node.js $(node --version) ($(command -v node))"
    echo "Installed npm $(npm --version) ($(command -v npm))"
}

install_system_deps() {
    echo "Updating apt package index..."
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -y

    echo "Upgrading installed system packages..."
    apt-get upgrade -y -o Dpkg::Options::="--force-confdef" -o Dpkg::Options::="--force-confold"

    echo "Installing required packages and build tools..."
    apt-get install -y --no-install-recommends \
        apt-transport-https \
        ca-certificates \
        curl \
        gnupg \
        jq \
        bubblewrap \
        git \
        iproute2 \
        dos2unix \
        sudo \
        build-essential \
        python3 \
        python3-venv \
        python3-pip \
        pkg-config \
        xz-utils \
        tar \
        gzip \
        bzip2 \
        unzip \
        coreutils \
        procps \
        libatomic1

    install_node_and_npm

    echo "System dependencies installed successfully."
}

ensure_local_bin_on_path() {
    local line='export PATH="$HOME/.local/bin:/usr/local/bin:$PATH"'
    for rc in "$HOME/.bashrc" "$HOME/.profile"; do
        if [[ ! -f "$rc" ]]; then
            printf '%s\n' "$line" > "$rc"
        elif ! grep -qF '$HOME/.local/bin' "$rc"; then
            printf '\n%s\n' "$line" >> "$rc"
        fi
    done
    export PATH="$HOME/.local/bin:/usr/local/bin:$PATH"
}

install_pi() {
    ensure_local_bin_on_path

    if has_linux_cmd pi; then
        echo "Pi is already installed: $(command -v pi)"
        pi --version || true
        return 0
    fi

    echo "Installing Pi coding agent via official installer (https://pi.dev/install.sh)..."
    curl -fsSL https://pi.dev/install.sh | sh

    ensure_local_bin_on_path

    if ! has_linux_cmd pi; then
        echo "ERROR: Pi installer completed, but 'pi' was not found in PATH ($PATH)." >&2
        echo "Check installer output above or install manually with:" >&2
        echo "  npm install -g --ignore-scripts @earendil-works/pi-coding-agent" >&2
        return 1
    fi

    echo "Pi installed: $(command -v pi)"
    pi --version || true
}

configure_pi_models() {
    local cfg="$1"

    if [[ -z "$cfg" || ! -f "$cfg" ]]; then
        echo "WARNING: Config file not found ($cfg); skipping ~/.pi/agent/models.json generation."
        return 0
    fi

    if ! jq -e . "$cfg" >/dev/null 2>&1; then
        echo "ERROR: Invalid JSON in config file: $cfg" >&2
        return 1
    fi

    local provider model_name api_proto api_key raw_base_url base_url
    provider="$(jq -r '.model_provider // "local"' "$cfg" | tr -d '\r')"
    model_name="$(jq -r '.model_name // empty' "$cfg" | tr -d '\r')"
    api_proto="$(jq -r '.model_api // "openai-completions"' "$cfg" | tr -d '\r')"
    api_key="$(jq -r '.model_api_key // "local"' "$cfg" | tr -d '\r')"
    raw_base_url="$(jq -r '.model_base_url // empty' "$cfg" | tr -d '\r')"

    if [[ -z "$model_name" || -z "$raw_base_url" ]]; then
        echo "WARNING: model_name or model_base_url missing in config; skipping models.json update."
        return 0
    fi

    base_url="$(resolve_auto_host "$raw_base_url")"

    local pi_agent_dir="$HOME/.pi/agent"
    local models_file="$pi_agent_dir/models.json"
    mkdir -p "$pi_agent_dir"

    local base_json='{"$schema":"https://pi.dev/schemas/models.schema.json","providers":{}}'
    if [[ -f "$models_file" ]] && jq -e . "$models_file" >/dev/null 2>&1; then
        base_json="$(cat "$models_file")"
    fi

    local tmp_file
    tmp_file="$(mktemp)"

    printf '%s' "$base_json" | jq \
        --arg provider "$provider" \
        --arg baseUrl "$base_url" \
        --arg api "$api_proto" \
        --arg apiKey "$api_key" \
        --arg modelId "$model_name" \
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

    mv "$tmp_file" "$models_file"
    echo "Configured Pi provider '$provider' (model: '$model_name', endpoint: $base_url)"
    echo "Saved Pi models config: $models_file"
}

verify_environment() {
    echo ""
    echo "=== ENVIRONMENT CHECK ==="
    for tool in curl jq git bwrap xz tar gcc g++ make python3 node npm pi; do
        if has_linux_cmd "$tool"; then
            echo "  [OK] $tool -> $(command -v "$tool")"
        else
            echo "  [MISSING] $tool"
        fi
    done

    if has_linux_cmd bwrap; then
        if bwrap --ro-bind / / --dev /dev --proc /proc -- true >/dev/null 2>&1; then
            echo "  [OK] bwrap sandbox test passed"
        else
            echo "  [WARN] bwrap is installed but a basic sandbox check failed."
            echo "         Ensure WSL2 is up to date (run 'wsl --update' on Windows)."
        fi
    fi
}

case "$MODE" in
    --system)
        install_system_deps
        ;;
    --user)
        install_pi
        configure_pi_models "$CONFIG_FILE"
        verify_environment
        ;;
    *)
        echo "Usage: $0 --system | --user <config.json>" >&2
        exit 1
        ;;
esac
