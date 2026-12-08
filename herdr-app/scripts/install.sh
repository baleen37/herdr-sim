#!/bin/sh
# Links the sim-rails mod (built from src/ by `npm run build`) into the Herdr app's
# home, so a `git pull` here updates it, and binds cmd-shift-a to open Session
# Rails beside Herdr's own `main` layout. No layout of its own: the rails are a
# pane. A sim-rails folder that isn't this link stops the install.
set -eu
src=$(cd "$(dirname "$0")/.." && pwd)
app=${HERDR_APP_HOME:-$HOME/.config/herdr-app}
mod="$app/mods/sim-rails"
if [ -L "$mod" ] && [ "$(readlink "$mod")" = "$src/mods/sim-rails" ]; then
  echo "mod: sim-rails already linked"
elif [ -e "$mod" ] || [ -L "$mod" ]; then
  echo "mod: $mod exists and isn't a link to this checkout; move it away first" >&2
  exit 1
else
  ln -s "$src/mods/sim-rails" "$mod"
  echo "mod: linked $mod"
fi

# Earlier installs: links to mods that are gone, and the herdr-sim layout they wrote.
for old in sim-prs sim-agents sim-folders sim-tabs; do
  link="$app/mods/$old"
  if [ -L "$link" ] && case "$(readlink "$link")" in "$src"/*) true ;; *) false ;; esac; then
    rm "$link"; echo "mod: removed the old $old link"
  fi
done
layout="$app/layouts/herdr-sim.json"
# Kept aside rather than deleted, in case it was edited by hand.
if [ -f "$layout" ] && grep -q '"cloned_from"' "$layout"; then
  aside="$layout.old-$(date +%Y%m%d%H%M%S)"
  mv "$layout" "$aside"; echo "layout: moved the herdr-sim layout an earlier install wrote to $(basename "$aside")"
  [ -f "${layout%.json}.svg" ] && mv "${layout%.json}.svg" "${layout%.json}.svg.old-${aside##*.old-}"
  if grep -q '"layout": *"herdr-sim"' "$app/shared.json" 2>/dev/null; then
    echo "layout: herdr-sim was the active layout; switch back with: herdr-app do layout.switch --name main"
  fi
fi

# keys.json: add the mod's keys, never replacing one the person bound. Keys an
# earlier install bound to sim-prs or the gone mods are removed; anything else
# in those sections is the person's and stays.
python3 - "$src/keys.json" "$app/keys.json" <<'PY'
import json, sys
ours, path = json.load(open(sys.argv[1])), sys.argv[2]
try:
    keys = json.load(open(path))
except FileNotFoundError:
    keys = {}
gone = ("sim-prs.", "sim-agents.", "sim-folders.", "sim-tabs.")
stale = lambda a: (isinstance(a, str) and a.startswith(gone)) or (isinstance(a, dict) and a.get("args", {}).get("mod") == "sim-prs")
changed = []
for section in [s for s in keys if s in ("global", "layout:herdr-sim", "mod:sim-prs")]:
    for key, action in list(keys[section].items()):
        if stale(action):
            del keys[section][key]
            changed.append(f"removed {section} {key}")
    if not keys[section]:
        del keys[section]
for section, binds in ours.items():
    have = keys.setdefault(section, {})
    for key, action in binds.items():
        if key not in have:
            have[key] = action
            changed.append(f"added {section} {key}")
        elif have[key] != action:
            print(f"keys: {section} {key} is yours ({have[key]}), kept")
if changed:
    with open(path, "w") as f:
        json.dump(keys, f, indent=2, ensure_ascii=False)
        f.write("\n")
    print("keys: " + ", ".join(changed))
PY

herdr-app check "$mod"

# The rails run `herdr-sim --rails-json`. An older herdr-sim fails on the flag or
# prints nothing, so look for the JSON rather than the exit code.
if ! command -v herdr-sim >/dev/null 2>&1; then
  echo "herdr-sim isn't on PATH: the rails will show an error until it is" >&2
  echo "  (cargo build --release here, then link target/release/herdr-sim into ~/.local/bin)" >&2
elif ! herdr-sim --rails-json 2>/dev/null | grep -q '"tasks"'; then
  echo "herdr-sim on PATH ($(command -v herdr-sim)) doesn't know --rails-json: update it" >&2
fi
echo "Open Session Rails with cmd-shift-a (or \"Session Rails\" in the palette)"
