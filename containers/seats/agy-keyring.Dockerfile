# The native Antigravity login needs Secret Service under the managed login pod's UID.
# Install only the service. The login session owns its private bus and keyring.
RUN apt-get update \
 && apt-get install -y --no-install-recommends dbus-daemon gnome-keyring \
 && rm -rf /var/lib/apt/lists/* \
 && (getent group 10001 >/dev/null || groupadd --gid 10001 wicked-agy-login) \
 && (getent passwd 10001 >/dev/null || useradd --uid 10001 --gid 10001 \
      --home-dir /home/login --no-create-home --shell /usr/sbin/nologin wicked-agy-login)

RUN cat > /usr/local/bin/wicked-agy-login <<'EOF'
#!/bin/sh
set -eu
umask 077

# The login volume is private to this terminal. Answer requests recreate the
# broker's profile in a private temporary directory for one CLI invocation.
profile="$HOME/agy-google"
case "${1:-}" in
  login)
    [ ! -e "$profile" ] && [ ! -L "$profile" ] || exit 1
    staged="$(mktemp -d "$HOME/.agy-google.XXXXXXXX")"
    ;;
  status)
    [ -d "$profile" ] && [ ! -L "$profile" ] || exit 1
    staged=""
    ;;
  answer)
    staged="$(mktemp -d /tmp/.agy-google.XXXXXXXX)"
    profile="$staged"
    ;;
  *)
    exit 2
    ;;
esac
runtime="$(mktemp -d /tmp/wicked-agy-login.XXXXXXXX)"
cleanup() {
    rm -rf -- "$runtime"
    if [ -n "$staged" ]; then rm -rf -- "$staged"; fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
export XDG_RUNTIME_DIR="$runtime"
request="$runtime/request.json"
if [ "$1" = answer ]; then
    head -c 2097153 > "$request"
    [ "$(wc -c < "$request")" -le 2097152 ] || exit 1
    jq -e '
        type == "object" and (.profile.version == 1)
        and (.profile.unlock | type == "string")
        and (.profile.keyring | type == "string")
        and (.profile.session == null or (.profile.session | type == "string"))
        and (.profile.cliToken == null or (.profile.cliToken | type == "string"))
        and (.prompt | type == "string" and length > 0)
        and (.model == null or (.model | type == "string" and test("^[a-zA-Z0-9][a-zA-Z0-9._:/-]{0,127}$")))
        and (.effort == null or (.effort | IN("none","low","medium","high","xhigh","max")))
    ' "$request" >/dev/null 2>&1 || exit 1
    mkdir -p "$profile/home/.local/share/keyrings" "$profile/home/.gemini/antigravity-cli"
    restore() {
        jq -r "$1 // empty" "$request" > "$runtime/encoded"
        if [ -s "$runtime/encoded" ]; then
            base64 --decode < "$runtime/encoded" > "$profile/$2" 2>/dev/null
        fi
    }
    restore .profile.unlock keyring-unlock
    restore .profile.keyring home/.local/share/keyrings/login.keyring
    restore .profile.session home/.gemini/antigravity-unified-session
    restore .profile.cliToken home/.gemini/antigravity-cli/antigravity-oauth-token-unified
    [ -s "$profile/home/.local/share/keyrings/login.keyring" ] || exit 1
fi
if [ "$1" = login ]; then
    head -c 32 /dev/urandom | base64 > "$staged/keyring-unlock"
    profile="$staged"
fi
[ -f "$profile/keyring-unlock" ] && [ ! -L "$profile/keyring-unlock" ] \
    && [ "$(wc -c < "$profile/keyring-unlock")" -eq 45 ] || exit 1
export HOME="$profile/home"
export XDG_DATA_HOME="$HOME/.local/share"
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_CACHE_HOME="$runtime/cache"
export XDG_STATE_HOME="$runtime/state"
mkdir -p "$HOME" "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_STATE_HOME"
dbus-run-session -- sh -eu -c '
    gnome-keyring-daemon --unlock --components=secrets < "$1" >/dev/null 2>&1
    dbus-send --session --dest=org.freedesktop.secrets --print-reply --reply-timeout=3000 /org/freedesktop/secrets org.freedesktop.Secret.Service.ReadAlias string:default >/dev/null
    if [ "$2" = login ]; then agy login --no-browser; fi
    agy login --status >/dev/null 2>&1
    if [ "$2" = answer ]; then
        prompt="$(jq -rj ".prompt" "$3" && printf x)"
        case "$prompt" in -*) prompt=" $prompt";; esac
        settings="{\"permissions\":{\"deny\":[\"read_file(*)\",\"write_file(*)\",\"command(*)\",\"read_url(*)\",\"execute_url(*)\",\"download_url(*)\",\"mcp(*)\"]},\"allowNonWorkspaceAccess\":false}"
        mkdir -p "$XDG_RUNTIME_DIR/work"
        cd "$XDG_RUNTIME_DIR/work"
        model="$(jq -r ".model // empty" "$3")"
        effort="$(jq -r ".effort // empty" "$3")"
        set -- --no-server --sandbox --disable-slash-commands --settings "$settings" --output-format stream-json --print-timeout 90s
        if [ -n "$model" ]; then set -- "$@" "--model=$model"; fi
        if [ -n "$effort" ]; then set -- "$@" "--effort=$effort"; fi
        exec agy "$@" "-p=${prompt%x}"
    fi
' wicked-agy-private-session "$profile/keyring-unlock" "$1" "$request"
if [ "$1" = login ]; then
    mv -T -- "$staged" "${staged%/*}/agy-google"
    staged=""
fi
EOF
RUN chmod 0555 /usr/local/bin/wicked-agy-login
