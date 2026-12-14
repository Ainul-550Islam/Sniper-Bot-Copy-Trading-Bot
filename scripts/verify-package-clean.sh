#!/usr/bin/env bash
# ============================================================================
# scripts/verify-package-clean.sh — read-only "is this package clean?" audit.
# Part A batch 10.
#
# WHY THIS EXISTS
#   build-release-package.sh builds the buyer package AND guards it, but a
#   buyer (or CI) handed an already-built ZIP needs to verify cleanliness
#   WITHOUT rebuilding. This script runs the same content guards over a file
#   set and adds the batch-10 funded-keypair leak scan. It NEVER writes or
#   modifies anything — it only reads and reports, fail-closed.
#
# USAGE
#   scripts/verify-package-clean.sh                 # audit the shippable set
#                                                   #   (git-tracked files, or
#                                                   #   SNAPSHOT-MANIFEST.sha256
#                                                   #   when there is no .git)
#   scripts/verify-package-clean.sh <PACKAGE_DIR>   # audit a delivered package
#                                                   #   directory tree as-is
#
# GUARDS (any finding => exit 1, nothing shipped is trusted):
#   1  no ELF / Mach-O / PE binaries
#   2  no single file larger than 5 MB
#   3  no secrets-shaped files (.env, *.pem, *.key, *keypair*.json, wallet.json,
#      credentials data files, .netrc, id_rsa / id_ed25519)
#   4  no forbidden trees (.git, target, node_modules, .cargo/bin, .config,
#      docs/archive, rustup-init.sh) — these must never reach a buyer
#   5  LICENSE is the proprietary text, not MIT, with no unfilled placeholder
#   6  (optional) gitleaks funded-keypair rules, when gitleaks is on PATH
#
# Exit 0 = clean; exit 1 = at least one finding. No result is invented: if a
# guard cannot run (e.g. gitleaks absent) it is reported as SKIPPED, not PASS.
# ============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MAX_FILE_BYTES=$((5 * 1024 * 1024))
FAIL=0

# --- determine the file set -------------------------------------------------
# A directory argument audits that tree as-is (a delivered package). With no
# argument we audit the shippable allow-list: git-tracked + untracked-not-
# ignored files in a checkout, else the shipped SNAPSHOT-MANIFEST.sha256.
TARGET_DIR="${1:-}"
LIST="$(mktemp)"
trap 'rm -f "$LIST"' EXIT

if [ -n "$TARGET_DIR" ]; then
    [ -d "$TARGET_DIR" ] || { echo "ERROR: not a directory: $TARGET_DIR" >&2; exit 1; }
    BASE="$(cd "$TARGET_DIR" && pwd)"
    echo "[verify-package-clean] auditing package directory: $BASE"
    ( cd "$BASE" && find . -type f | sed 's|^\./||' ) | sort -u > "$LIST"
else
    BASE="$ROOT"
    cd "$ROOT"
    if git rev-parse --git-dir >/dev/null 2>&1; then
        echo "[verify-package-clean] auditing git-tracked shippable set"
        { git ls-files --cached; git ls-files --others --exclude-standard; } \
            | sort -u \
            | grep -v -E '^(docs/archive/|buyer-release/|\.git/|target/|node_modules/)' \
            > "$LIST"
    elif [ -f "$ROOT/SNAPSHOT-MANIFEST.sha256" ]; then
        echo "[verify-package-clean] no .git — auditing SNAPSHOT-MANIFEST.sha256 set"
        sed -n 's/^[0-9a-f]\{64\}  //p' "$ROOT/SNAPSHOT-MANIFEST.sha256" | sort -u > "$LIST"
    else
        echo "ERROR: no directory argument, no .git, and no SNAPSHOT-MANIFEST.sha256 — nothing to audit." >&2
        exit 1
    fi
fi

[ -s "$LIST" ] || { echo "ERROR: file set is empty — refusing to claim clean." >&2; exit 1; }
echo "[verify-package-clean] file set: $(wc -l < "$LIST") files"

# --- GUARD 4: forbidden trees (must never reach a buyer) --------------------
# In a directory audit these are hard failures. In the git-set audit they are
# already excluded above, so this only fires on a real package directory.
if grep -E '(^|/)(\.git|target|node_modules|\.cargo/bin|\.config|docs/archive)(/|$)|^rustup-init\.sh$' "$LIST" | grep -q .; then
    echo "ERROR: forbidden tree/file present:" >&2
    grep -E '(^|/)(\.git|target|node_modules|\.cargo/bin|\.config|docs/archive)(/|$)|^rustup-init\.sh$' "$LIST" >&2
    FAIL=1
fi

# --- GUARD 3: secrets-shaped paths ------------------------------------------
SECRETS_RE='(^|/)(\.env|\.env\.[A-Za-z0-9._-]+|credentials\.(json|ya?ml|toml|txt)|\.netrc|id_rsa|id_ed25519|.*\.pem|.*\.key|.*keypair.*\.json|wallet\.json)'
if grep -E "$SECRETS_RE" "$LIST" | grep -v -E '\.env\.(template|example|sample)$' | grep -q .; then
    echo "ERROR: secrets-shaped files present:" >&2
    grep -E "$SECRETS_RE" "$LIST" | grep -v -E '\.env\.(template|example|sample)$' >&2
    FAIL=1
fi

# --- GUARDS 1 & 2: per-file binary magic + size -----------------------------
while IFS= read -r f; do
    [ -f "$BASE/$f" ] || continue
    size=$(wc -c < "$BASE/$f")
    if [ "$size" -gt "$MAX_FILE_BYTES" ]; then
        echo "ERROR: file larger than 5 MB: $f ($size bytes)" >&2
        FAIL=1
        continue
    fi
    magic=$(head -c 4 "$BASE/$f" | od -A n -t x1 | tr -d ' \n' || true)
    case "$magic" in
        7f454c46*) echo "ERROR: ELF binary: $f" >&2; FAIL=1 ;;
        feedface*|cefaedfe*|cffaedfe*|cafebabe*) echo "ERROR: Mach-O/Java-class binary: $f" >&2; FAIL=1 ;;
        4d5a*) echo "ERROR: PE/DOS executable: $f" >&2; FAIL=1 ;;
    esac
done < "$LIST"

# --- GUARD 5: LICENSE sanity ------------------------------------------------
if [ -f "$BASE/LICENSE" ]; then
    if head -1 "$BASE/LICENSE" | grep -qi '^MIT License'; then
        echo "ERROR: LICENSE is still the MIT text." >&2; FAIL=1
    fi
    if grep -q '\[SELLER LEGAL ENTITY NAME\]' "$BASE/LICENSE"; then
        echo "ERROR: LICENSE still contains the '[SELLER LEGAL ENTITY NAME]' placeholder." >&2; FAIL=1
    fi
else
    echo "ERROR: LICENSE missing — a package cannot ship without it." >&2; FAIL=1
fi

# --- GUARD 6: funded-keypair leak scan (optional, never a silent PASS) ------
if command -v gitleaks >/dev/null 2>&1; then
    echo "[verify-package-clean] running gitleaks funded-keypair rules"
    if ! gitleaks detect --source "$BASE" --no-git --config "$ROOT/.gitleaks.toml" --redact >/dev/null 2>&1; then
        echo "ERROR: gitleaks reported secret/keypair material in the package." >&2
        FAIL=1
    fi
else
    echo "[verify-package-clean] SKIPPED gitleaks (not on PATH) — install gitleaks 8.x for the funded-keypair scan; this guard did NOT run."
fi

# --- verdict ----------------------------------------------------------------
if [ "$FAIL" -ne 0 ]; then
    echo "[verify-package-clean] FAILED: the package is NOT clean — fix the findings above." >&2
    exit 1
fi
echo "[verify-package-clean] CLEAN: no binaries, oversized files, secrets, forbidden trees, or licence problems found."
