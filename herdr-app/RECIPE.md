# Session Rails

herdr-sim's side rail for the Herdr app, modeled on Claude Code's right rail: a pane right of the terminals showing where the focused terminal is, what its Claude Code or Codex session changed, and what it runs in the background. It sits on Herdr's own `main` layout; there is no layout of its own.

## What you see

- **The pane**, right of the focused terminal, 380px wide, named "Session Rails" in its pane header. `background`, a 1px `border` at its left (`accent` while it has the keyboard).
- **Sections**: Environment, Changes and Background tasks, each titled 14px semibold in `foreground`; every section after the first sits under a 1px `border` rule, as in Claude Code's rail.
- **Environment**: a row per fact, a 15px line icon (`muted`, the shipped `mods/workspace-chrome/*.svg`) then the value. Hovered, a row takes `hover` and a tooltip names it with the whole value (`Branch: main`).
  - `folder`: the folder, then `· ~/parent` (`dim`, home shortened to `~`).
  - `git-branch`: the checkout's branch, and `archive`: `owner/name` from the `origin` remote; each left out when there is none.
  - "No local folder" for a remote terminal.
- **Changes**: one list, no subheadings, all expanded. "No changes or PRs" when empty.
  - First, a row per checkout with uncommitted changes: `±` (`dim`), the repo, a linked worktree's branch (11px `dim`), then `+a` (`ansi2`) and `−d` (`ansi1`) at the right.
  - Then the branch's PR, then the session's other PRs, newest first. A PR row: an 8px dot in GitHub's state colour (Open `#238636`, Draft `#6e7681`, Merged `#8957e5`, Closed `#da3633`), the title, and `⋯` at the right. Below: `repo #N` (`dim`), `+additions` (`ansi2`), `−deletions` (`ansi1`), `✓` when approved.
  - `⋯` unfolds "Diff" and "Open in browser" under the row.
- **Background tasks**: running tasks first, newest first. A row is a spinner (`working`), `$` (a command) or `◆` (an agent), the title, and how long ago it started (`now`, `6m`, `2h`, `3d`).
  - Finished tasks fold under one "▸ N finished" row; a click unfolds them, each with `✓` (`dim`) or `✕` (`ansi1`) for anything but `completed`.
  - "No background tasks", or why there are none: not an agent terminal, or no session found.
- **The diff and the log**: herdr-sim's diff view (`--diff-pane`), or `tail -f` of a task's output, in a terminal split right of the session's terminal.

## How it behaves

- `cmd-shift-a` (global: `pane.split {direction: right, mod: sim-rails}`) or the palette's "Session Rails" splits the focused pane. Once its pane is listed (one of this mod's in the shown tab that no running copy has: a module-scope `claimed` set; its tab is the rails' tab, even when split into a tab not shown), a copy that finds older copies in its tab closes them and itself, so the same key closes it; otherwise it moves to the tab's right edge: it walks `pane.go right` from itself through the CLI (`herdr-app do`, `herdr-app status`: `focused()` inside one task doesn't follow the commands it runs), and if a pane is there it splits that one (props `placed`) and closes itself, so the rails sit right of the rightmost pane, never between two. The keyboard goes back to the terminal it was opened from; from a terminal that means one split that shows and goes. With the rails focused, `mod:sim-rails` binds `cmd-shift-a` to `pane.close`, and `q` closes too. Left the only pane in their tab (every terminal closed), the rails close themselves, and the tab goes with them. There is no pane-closed event: closing a pane redraws the mods (`spaces()` changed), and `render` checks then. A tab not shown isn't drawn, so its rails close when it is shown again.
- Width: the pane measures itself once (`on_size_change`, divided by `settings().zoom`) and moves its left edge once with `herdr-app do pane.resize {pane, direction, px}` to 380px: right to narrow it, left to widen it, widening only while the pane it split keeps 300px. One move, no shaking.
- It follows the focused terminal in its own tab (`focused()`'s pane in `panes()`: `terminal`, `cwd`). Focused itself, or with another tab shown, it keeps the last terminal while that terminal lives; otherwise it takes the tab's first. It looks again whenever that changes, when that terminal's agent changes state (a turn starting or ending: `agents()`'s `since`; a done agent turning idle when looked at keeps it), a second after files change under the terminal's folder or a checkout with changes (`watchFolder`; paths under `.git` and `node_modules`, and the watched folder's own `target`, don't count: herdr-sim's own `git status` writes `.git/index`, and a source folder named `target` deeper down is code), and every 30 seconds while its tab is shown and the window is visible (`window()?.visible`); a poll skipped while hidden runs on the next render that shows them. Rows show only for the terminal they were looked up for: after focus moves, the old terminal's rows go, and the new terminal's last look (the rails keep the last 20) shows at once while it is looked at again; a terminal never looked at shows nothing until its rows come.
- A checkout row opens that checkout's diff (`checkout:<top>`). A PR row opens the PR in the browser (`xdg-open`, else `open`; `explorer` on Windows); its Diff opens the PR's diff (`pr:<url>`). Both split the session's terminal right with `env HERDR_SIM_DIFF_SOURCE=<source> herdr-sim --diff-pane`; `q` ends the diff and its pane goes. A row whose diff or log pane is still open focuses that pane (`pane.focus`) instead of opening another: the split goes through `herdr-app do pane.split`, which prints the new pane.
- A Claude Code command's row (one with an output file) splits `tail -n +1 -f <output>` right of the terminal. Agent rows only show.
- The keyboard: `pane.go` moves into the rails (mod.json `focusable`). `j`/`k` (or arrows) move, `gg`/`G` go to the ends (the list scrolls to the selected row: `ScrollHandle.scroll_to_item`), `Enter` does the row's click, `d` the diff, `q` closes, `Escape` goes back left.
- Each look is one `herdr-sim --rails-json [--pid <claude pid>] [--codex-title <title>] [--cwd <folder>]`, which prints `{ session, environment, changes, branch, prs, tasks }`.
  - `changes` covers the terminal's folder and every folder the session worked in.
  - PR details are kept between runs (`fresh`: open PRs 30 s, merged and closed 10 min, a failed fetch 10 min) in `$TMPDIR/herdr-sim/app-prs.json`; the branch PR as the sidebar finds it, in `app-cache.json`.
  - Tasks come from the transcript, read only past where the last run stopped (`app-tasks-v2.json`).
- Tasks, Claude Code: a `tool_use` with `run_in_background` starts one (`Bash` → a command, `Agent` → an agent; an `async_launched` agent result too). Its result names the task id (`backgroundTaskId`, `agentId`). A result without one (denied, interrupted) marks it failed. A `<task-notification>` with that id, in a queued message or a user message (never a tool result quoting one), ends it with its `<status>`; one record may carry several. The output file is the notification's `<output-file>`, or `/private/tmp/claude-<uid>/<project>/<session>/tasks/<id>.output` while it runs.
- Tasks, Codex: a `SubAgentActivity` `started` / `completed` pair (titled by its `agent_path`'s last part), and a command whose output says it is still running after its first wait (a `session_id`, or "session ID <n>"), run through code mode's `exec` or as a direct `exec_command` call, ended by the `CommandExecution` of that `process_id`. Both show as agents.
- A terminal on another machine (`machine/t1`) shows nothing.

## Built from

- **Keys** (`keys.json`): `global` → `cmd-shift-a: pane.split {direction: right, mod: sim-rails}`; `alt-1`…`alt-9`, `alt-0`: `agent.select:1`…`10` (the Nth agent in the Agents list), as the old herdr-sim layout's keys; `alt-up`/`alt-down` and `alt-[`/`alt-]`: `agent.prev`/`agent.next` (Option+[ and ] no longer type “ and ‘ in terminals); `ctrl-[`/`ctrl-]`: `space.prev`/`space.next` (takes Ctrl+[ from terminals, where it types Escape); `mod:sim-rails` → `cmd-shift-a: pane.close`. Merged by `scripts/install.sh` without replacing a key the person bound.
- **Mod** `mods/sim-rails/`, built by `tsc` from `src/` (the built `.js` is committed, since Herdr loads it): `main.ts` is the rails; `links.ts` holds the `--rails-json` types and pure helpers (`repoOf`, `stateOf`, `splitDiff`, `ago`), tested under node in `tests/`. `mod.json`: `place: none`, `focusable`, a palette entry.
- **herdr-sim**: `--rails-json` (`changes::app_json`, `environment`, `app_changes`) and `tasks.rs` (`claude_tasks`, `codex_tasks`, `TaskState`). `--diff-pane` (`diff::run`).
- **herdr**: `agents`, `panes`, `focused`, `theme`, `terminals`, `settings`, `exec`, `run` (`pane.split`, `pane.close`, `pane.rename`, `pane.go`), `nextCommand`, `props` (`bin`, the herdr-sim to run, default `herdr-sim` on PATH), `window`, `checking` (under `herdr-app check` the rails only draw: no herdr-sim run, no timers).
- **Programs**: `herdr-sim` (which runs `git`, `gh pr view` and `gh api graphql`), `herdr-app` (`pane.resize`), `tail`, `xdg-open` / `open`.

## Watch out

- At a new mod pane's `init`, `panes()` doesn't list it yet, sometimes not on the first render either; split into a tab not shown, the copy starts later with its pane already listed, and with another tab focused. Its appearing redraws the mods, so naming, sizing and the toggle's self-close happen in `render` once it is listed (the commands in `cx.spawn`). The width comes from `on_size_change`, which redraws.
- `pane.split` has no size, and `run("pane.resize")` from a mod does nothing: the resize goes through `exec("herdr-app", ["do", "pane.resize", …])`. A `px` beyond the window is refused.
- A mod draws, so `render` runs, only while the window is visible: with Herdr covered, the placing and sizing wait until it shows.
- Closing its own pane ends the copy's tasks: run what must follow (the split, the focus) before `pane.close` on itself.
- Side effects in `render()` (`exec`, `setShared`) don't run reliably: keep them in timers and tasks.
- The mod folder is linked, not copied. Herdr doesn't draw a mod's own SVGs through a link, so the spinner is the shipped `mods/workspace-chrome/spinner.svg`, and a linked mod doesn't reload on save: close and reopen the rails.
- `pane.split` takes `argv` but no environment: the diff source goes through `env`.
- `hc get` run from a mod never returns: take the pid from `terminals()`, which carries `foreground`.
- herdr-sim fails on a flag it doesn't know, so a binary older than the rails shows its own error in the red row (`unknown flag --rails-json`); builds older still print nothing, shown as "herdr-sim doesn't know --rails-json: update it". `scripts/install.sh` checks for the JSON.
- `theme()` is typed `Record<string, string>` while gpui-kit wants `` `#${string}` ``: `main.ts` casts it once. `npm run check` needs the app's own type files (`npm run types`); CI builds with `--noCheck` and fails when the committed `.js` differs from `src/`'s build.
- `herdr-app shot` returns the last drawn frame: with the window covered it can be minutes old.
- Herdr writes `gpui-kit.d.ts` and `jsconfig.json` into every mod folder; `.gitignore` keeps them out.
- Claude Code's `pr-link`, `run_in_background`, `backgroundTaskId` and `<task-notification>` records, and Codex's rollout items, are not documented APIs and may change.

## Done when

- `npm run check`, `npm test` and `npm run build` (no diff) pass in `herdr-app/`, and `herdr-app check ~/.config/herdr-app/mods/sim-rails` passes.
- `herdr-sim --rails-json --pid <a claude pid> --cwd <dir>` prints that session's environment, changes, PRs and tasks.
- `cmd-shift-a` opens the rails at 380px in one move; again (from the terminal or the rails) closes them.
- A checkout row opens its diff right of the terminal; a PR opens on github.com; `⋯` → Diff opens the PR's diff.
- A running background command shows with a spinner; a click opens its log; once done it moves under "N finished".
