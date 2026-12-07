#!/usr/bin/env bash
# Renders the README screenshots (docs/media/*.png) from a scripted demo session.
# No accounts, no tokens: the fake ACP agent plays every harness with canned lines
# (tests/e2e/fake-acp-agent.py, FAKE_SCRIPT). Needs tmux, jq, python3, chromium.
set -u
export LC_ALL=C.UTF-8
root="$(cd "$(dirname "$0")/.." && pwd)"
. "$root/tests/e2e/lib.sh"
e2e_setup

fake="$root/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
media="$root/docs/media"; mkdir -p "$media"
export HOME="$E2E_TMP/home"; mkdir -p "$HOME/code"   # so folders show as ~/code/…

shot() { # <name> <width> <height>
  sleep 0.8
  tmux capture-pane -t "$E2E_SESSION" -e -p > "$E2E_TMP/$1.ansi"
  python3 "$root/tests/e2e/ansi2html.py" "$E2E_TMP/$1.ansi" "$E2E_TMP/$1.html" "$1"
  chromium --headless --disable-gpu --no-sandbox --hide-scrollbars --window-size="$2,$3" \
    --screenshot="$media/$1.png" "file://$E2E_TMP/$1.html" >/dev/null 2>&1
  echo "wrote docs/media/$1.png"
}
say() { type_text "$1"; press Enter; }
ws() { while ! "$@" >/dev/null 2>&1; do sleep 0.2; done; }

script="$E2E_TMP/script.json"
cat > "$script" <<'JSON'
[
 {"when": "Tidy up my dotfiles", "do": "CALL rename_project {\"name\":\"Dotfiles tidy-up\"}\nSAY Happy to. What bugs you most right now: the **shell startup time** or the duplicated aliases?"},
 {"when": "iOS app crashes", "do": "CALL rename_project {\"name\":\"iOS launch crash\"}\nCALL start_thread {\"title\":\"Read the crash logs\",\"harness\":\"claude\",\"task\":\"CRASH\",\"readonly\":true}\nSAY I asked **Claude** to go through the crash logs first. I'll tell you what it finds."},
 {"when": "CRASH", "do": "SLEEP 900"},
 {"when": "Ship the new pricing page", "do": "CALL rename_project {\"name\":\"Pricing page launch\"}\nCALL start_thread {\"title\":\"Build the pricing page\",\"harness\":\"codex\",\"task\":\"Build /pricing with the three plans from the brief (Free, Pro, Team), monthly/yearly toggle, and tests.\"}\nCALL start_thread {\"title\":\"Stripe webhook bug\",\"harness\":\"copilot\",\"task\":\"WEBHOOK\"}\nCALL start_thread {\"title\":\"Update the docs\",\"harness\":\"agy\",\"task\":\"DOCS\",\"readonly\":true}\nSAY Three separate jobs, so three threads:\nSAY - **Build the pricing page** on Codex (heavy coding)\nSAY - **Stripe webhook bug** on Copilot (logs and a small fix)\nSAY - **Update the docs** on Antigravity\nSAY I'll tell you when each one reports back."},
 {"when": "WEBHOOK", "do": "SH mkdir -p api && printf 'export const tolerance = 300\\n' > api/webhook.ts\nSAY Found it: the webhook rejects events older than **5 seconds**, and Stripe retries arrive later.\nSAY Raised the tolerance to `300` seconds in `api/webhook.ts`, as Stripe recommends."},
 {"when": "DOCS", "do": "SLEEP 4\nSAY Drafted the new pricing section for the docs. One question before I finish."},
 {"when": "Stripe webhook bug", "do": "SAY **Stripe webhook bug** is fixed: retries were rejected after 5 s. The change is one line in `api/webhook.ts`; press **Apply** to bring it in."},
 {"when": "Update the docs", "do": "CALL mark_needs_you {\"thread_id\":3,\"question\":\"Keep the old v1 pricing table in the docs, or remove it?\"}\nSAY **Update the docs** has a question for you (see its card)."}
]
JSON

cat > "$cfg" <<CFG
# demo: every harness is the fake agent (no models, no accounts)

[[harnesses]]
id = "claude"
name = "Claude"
command = ["$fake"]
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "claude", FAKE_SCRIPT = "$script" }

[[harnesses]]
id = "codex"
name = "Codex"
command = ["$fake"]
env = { FAKE_MODE = "echo", FAKE_NAME = "codex", FAKE_DELAY = "0.2", FAKE_ACTIVITY = "900" }

[[harnesses]]
id = "copilot"
name = "Copilot"
command = ["$fake"]
env = { FAKE_MODE = "tools", FAKE_NAME = "copilot", FAKE_SCRIPT = "$script" }

[[harnesses]]
id = "agy"
name = "Antigravity"
command = ["$fake"]
env = { FAKE_MODE = "tools", FAKE_NAME = "agy", FAKE_SCRIPT = "$script" }
CFG

mkrepo() { mkdir -p "$1"; git -C "$1" init -q -b main; git -C "$1" config user.email demo@example.com; git -C "$1" config user.name Demo
  printf '# %s\n' "$(basename "$1")" > "$1/README.md"; git -C "$1" add -A; git -C "$1" commit -qm init; }
mkrepo "$HOME/code/dotfiles"; mkrepo "$HOME/code/ios-app"; mkrepo "$HOME/code/pricing"

# three projects, oldest first (Home lists the most recent on top)
for p in "dotfiles|Tidy up my dotfiles, they've grown messy." "ios-app|Find out why the iOS app crashes on launch."; do
  dir="${p%%|*}"; msg="${p#*|}"
  tui_start 118 34 "$HOME/code/$dir"; wait_for 's w a r m' 15 || fail "home"
  say "$msg"; wait_for '← Projects' 10 || fail "project"; sleep 2
  press Escape; wait_for 'your projects' 10; press C-c; sleep 0.5
done

tui_start 118 34 "$HOME/code/pricing"; wait_for 's w a r m' 15 || fail "home"
say "Ship the new pricing page: build it, fix the Stripe webhook bug people keep hitting, and update the docs."
wait_for '← Projects' 10 || fail "project"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_for 'Waiting for your answer' 40 || fail "docs question"
wait_for 'Apply' 20 || fail "apply"
sleep 2
shot project 1160 720

# the Codex thread, working
n="$(screen | grep -n 'Build the pricing page' | tail -1 | cut -d: -f1)"; line="$(screen | sed -n "${n}p")"
prefix="${line%%Build the pricing page*}"; click $(( ${#prefix} + 1 )) "$n"
wait_for 'Running tests' 15 || fail "codex activity"
shot thread 1160 720
press Escape; wait_for '← Projects' 5
press Escape; wait_for 'your projects' 10
shot home 1160 720
press C-c
echo "done"
