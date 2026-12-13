#!/usr/bin/env bash
# Run from a checkout. All persistent state stays in the ignored run/ directory.
set +x
set -euo pipefail
umask 077
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

options=()
origin=http://127.0.0.1:8780
while (( $# )); do
    case "$1" in
        --allow-luna-safety-retention)
            options+=("$1")
            shift
            ;;
        --origin|--repo|--request-limit)
            (( $# >= 2 )) || fail "Missing value for $1"
            if [[ "$1" == --origin ]]; then origin=$2; fi
            options+=("$1" "$2")
            shift 2
            ;;
        *) fail 'Usage: ./start.sh [--allow-luna-safety-retention] [--origin URL] [--repo ID=/path] [--request-limit N]' ;;
    esac
done

[[ ! -L run ]] || fail 'Refusing a symlink at run/.'
mkdir -p run
[[ -O run ]] || fail 'Run as the owner of run/.'
chmod 700 run
for path in run/board.db run/admin.key run/openrouter.key; do
    [[ ! -L "$path" ]] || fail "Refusing a symlink at $path."
    if [[ -e "$path" ]]; then
        [[ -f "$path" && -O "$path" && -s "$path" ]] || fail "Check the owner and contents of $path."
    fi
done
if [[ -e run/board.db && ! -e run/admin.key || ! -e run/board.db && -e run/admin.key ]]; then
    fail 'Found only one of run/board.db and run/admin.key. Restore the matching pair before starting.'
fi

command -v cargo >/dev/null || fail 'Install stable Rust with Cargo first.'
(
    unset OPENROUTER_API_KEY OPENROUTER_API_KEY_FILE SWARMBOARD_KEY SWARMBOARD_KEY_FILE
    cargo build --locked --release --target-dir target
)
bin=./target/release/swarmboard

if [[ -z ${OPENROUTER_API_KEY_FILE:-} && -z ${OPENROUTER_API_KEY:-} ]]; then
    if [[ ! -e run/openrouter.key ]]; then
        [[ -t 0 ]] || fail 'Use an interactive terminal or set OPENROUTER_API_KEY_FILE.'
        IFS= read -r -s -p 'OpenRouter API key (hidden, saved to run/openrouter.key): ' provider_key
        printf '\n' >&2
        [[ -n "$provider_key" && "$provider_key" != *[[:space:]]* && ${#provider_key} -lt 1024 ]] ||
            fail 'Expected one nonempty key without whitespace.'
        # Never replace an existing credential, even if two launches overlap.
        ( set -C; printf '%s\n' "$provider_key" > run/openrouter.key )
        unset provider_key
    fi
    options+=(--openrouter-key-file run/openrouter.key)
fi

if [[ ! -e run/board.db ]]; then
    "$bin" --db run/board.db init --out run/admin.key
fi
printf 'Console: %s/  •  Sign in with run/admin.key\n' "$origin"
exec "$bin" --db run/board.db serve --bind 127.0.0.1:8780 "${options[@]}"
