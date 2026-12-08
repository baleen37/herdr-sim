# app-panel: Session Rails opens, follows focus, and opens diffs and logs

**What this covers**: `src/main.ts` as Herdr runs it on `main`: the toggle
(`init` closing older copies), the one-step 380px fit, refreshing on focus
change, the Environment / Changes / Background tasks sections, opening a diff
(`openDiff`) and a log (`openLog`), and the error row for a missing or too-old
herdr-sim. The data itself is `cli-rails-json.md`'s.

## Pre-state
- Herdr running on `main` with its window in front and drawing (`herdr-app shot`
  returns the last drawn frame; take two and compare).
- `herdr-app check ~/.config/herdr-app/mods/sim-rails` passes; `herdr-sim` on
  `PATH` is this checkout's release build.
- A space of its own for the test, so no one's work tab gets the splits:
  `herdr-app do space.new --folder $W` (below), and note the space you came from.
- A worktree of this repo on `fix/sidebar-session-state` (PR #61, merged) at
  `$W`, with one uncommitted edit (`echo x >> $W/README.md`), and a Claude Code
  session in it.

## Steps
1. With the Claude terminal focused, press `cmd-shift-a`; wait 2 s; shot.
2. Press `cmd-shift-a` again (terminal focused); then open it again, move into
   it (`cmd-alt-→`) and press `cmd-shift-a`.
3. Open it; click the `± herdr-sim` row; shot; `q` in the diff.
4. Click #61's `⋯`, then Diff; shot; `q`. Click #61's title.
5. Ask the Claude session to run `sleep 60` with `run_in_background`; wait 12 s;
   click its task row; shot. Wait 60 s more, then 12 s for the next look; shot.
6. Open the rails with a herdr-sim that isn't there:
   `herdr-app do pane.split '{"direction":"right","mod":"sim-rails","props":{"bin":"/nonexistent/herdr-sim"}}'`;
   wait 2 s; shot; close it.

## Expected
1. A pane titled "Session Rails" right of the terminal, about 380px wide
   (`herdr-app shot`), reached in one move. Environment: `<worktree> · ~/…`,
   `fix/sidebar-session-state`, `baleen37/herdr-sim`. Changes: `± herdr-sim +1`,
   then #61 with a purple dot. Background tasks: the sleep with a spinner.
2. Both presses close the rails and leave no blank pane. Fails if a pane stays.
3. A diff of the worktree fills a split right of the terminal; `q` removes it.
4. The PR's diff opens the same way; the title opens github.com/…/pull/61.
5. A split with `tail -f` of the task's output. After it finishes the row
   moves under "1 finished" (or more), `✓`.
6. A red row naming the missing program, and no rows.

## Cleanup
Close the test space, remove the worktree
and its branch, go back to the noted space.

## Sharp edges
- Steps 3–5 need clicks in the window: Herdr has no command that clicks a row.
- A linked mod doesn't reload on save: close and reopen the rails.
- `herdr-app do pane.split {mod: sim-rails}` works too, but splits the
  focused pane: in someone's active tab it lands beside their work.
