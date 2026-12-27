#!/bin/bash
# Standard tests only. Host isolation and device trials run separately.
set -euo pipefail
test "$(id -u)" -ne 0
test "$(uname -m)" = x86_64
cat /etc/os-release
# A successful build on a derivative's parent distribution can conceal
# a missing package source or an unexpected upstream image change.
(
    . /etc/os-release
    if [[ "$ID" != "$EXPECTED_DISTRO" ]]; then
        echo "Expected $EXPECTED_DISTRO but found $ID" >&2
        exit 1
    fi
    case "$ID" in
        debian) [[ "$VERSION_ID" == 13 ]] || exit 1 ;;
        linuxmint)
            [[ "$VERSION_ID" == 27 && "$VERSION_CODENAME" == adrien ]] || exit 1
            dpkg-query -W base-files | grep -F mint27 || exit 1
            ;;
        fedora) [[ "$VERSION_ID" == 45 ]] || exit 1 ;;
        arch) test -f /etc/arch-release || exit 1 ;;
        *) exit 1 ;;
    esac
)
python3 -I -S -c 'import os; print(os.confstr("CS_GNU_LIBC_VERSION"))'
cc --version
git --version
python3 --version
rustc --version --verbose

mkdir -p "$CARGO_HOME"
cat > "$CARGO_HOME/config.toml" <<'TOML'
[source.crates-io]
replace-with = "vendored"
[source.vendored]
directory = "/opt/vendor"
TOML

cargo test --workspace --frozen
cargo test --frozen -p slingy-platform --lib native_capture_refuses -- --ignored
cargo build --frozen --bin slingy
binary="$CARGO_TARGET_DIR/debug/slingy"
"$binary" inspect .

# Use the actual helper executable for this target. Only its tests can
# stop setup on demand. Recovery runs through the ordinary CLI.
helper=$(cargo test --lib -p slingy-platform --frozen --no-run --message-format=json |
    python3 -I -S -c '
import json, sys
rows = (json.loads(line) for line in sys.stdin)
path, = (row["executable"] for row in rows if row.get("executable")
         and row["target"]["name"] == "slingy_platform")
print(path)')
python3 -I -S .github/scripts/check-init.py "$binary" "$helper"
