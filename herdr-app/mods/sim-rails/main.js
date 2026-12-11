import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex, ScrollHandle } from "gpui-base";
import { agents, panes, focused, terminals, exec, run, theme, props, settings, nextCommand, window, checking, watchFolder } from "herdr";
import { ago, repoOf, splitDiff, stateOf } from "./links.js";
// This folder's name: `pane.split {mod}` opens it, and panes() names its panes with it.
const MOD = "sim-rails";
const TITLE = "Session Rails";
// The width the rails take once open (px at zoom 1), as Claude Code's right rail.
const WIDTH = 380;
// The least a widening leaves the pane left of the rails (px at zoom 1).
const KEEP = 300;
// How often the open rails ask again, for what changes without a turn (an edit by hand,
// a PR merged on GitHub): a turn starting or ending asks at once (see render). herdr-sim
// keeps open PRs' details 30 s, so a shorter poll would cost runs and no news.
const POLL = 30000;
// How many targets' last looks the rails keep (see seen).
const SEEN = 20;
// How long file changes settle before the rails ask again: a save or a checkout is many events.
const SETTLE = 1000;
// GitHub's own state colours, so they read the same in every theme.
const STATES = {
    OPEN: { label: "Open", color: "#238636" },
    DRAFT: { label: "Draft", color: "#6e7681" },
    MERGED: { label: "Merged", color: "#8957e5" },
    CLOSED: { label: "Closed", color: "#da3633" },
};
// Every pane of this mod.
const ours = () => panes().filter((p) => p.mod === MOD);
// The panes running copies have found as their own (see mine). Module scope, so every copy
// shares it: a pane none has is a new copy's.
const claimed = new Set();
// A changed path under the watched `dir` that can't change what the rails show: git's own
// files (herdr-sim's `git status` writes .git/index, which would wake the watch again) and
// build output (`node_modules` anywhere, `target` only at the folder's top: a source folder
// named `target` is code).
const noise = (dir, path) => /\/(\.git|node_modules)(\/|$)/.test(path) || path === `${dir}/target` || path.startsWith(`${dir}/target/`);
// herdr-sim before --rails-json fails on the flag; one older still prints nothing.
function parse(stdout) {
    try {
        return JSON.parse(stdout);
    }
    catch {
        throw new Error("herdr-sim doesn't know --rails-json: update it");
    }
}
// The herdr-sim to run: props { bin }, else the one on PATH.
const bin = () => props()?.bin ?? "herdr-sim";
function openUrl(url) {
    if (window()?.platform === "windows") {
        exec("explorer", [url]).catch(() => undefined);
        return;
    }
    exec("sh", ["-c", 'xdg-open "$1" >/dev/null 2>&1 || open "$1"', "sh", url]).catch(() => undefined);
}
// Session Rails: a pane right of the terminals, as Claude Code's right rail, showing the
// focused terminal's Environment, Changes and Background tasks. Opening it where it is
// already open closes it (cmd-shift-a from a terminal splits a new one, which closes both).
// The work is herdr-sim's (`--rails-json`, `--diff-pane`): this draws what it prints.
// props { bin } names the binary when it isn't `herdr-sim` on PATH.
export default class SimRails extends View {
    closing;
    // Its own pane, once listed.
    pane;
    // The terminal focused when it started: the keyboard goes back there after placing.
    from;
    // Once listed: placed (toggled off, or moved to the tab's right edge), named, sized to WIDTH (see render).
    placed;
    ready;
    named;
    fitted;
    // The tab the rails are in: they show its terminals only. The focused one until its pane is listed.
    tab;
    width;
    last;
    // What a row opened (its source → the pane): opening it again goes to that pane.
    opened;
    // The folders watched for file changes, each with its pending call.
    watches;
    settling;
    // The target and its agent's state at the last look: either changing asks again.
    looked;
    // A poll skipped while the tab or the window wasn't shown: render asks once they are.
    stale;
    view;
    // The last look for each target, newest last: a terminal focused again shows its rows at
    // once while it is looked at again.
    seen;
    // view, while it is the current target's (see render).
    current;
    error;
    busy;
    again;
    handle;
    selected;
    pendingG;
    menu;
    // The row marked this render (see marked).
    mark;
    showDone;
    // The rows' scroll area: a key that moves the selection reveals it (scroll_to_item).
    scroll;
    reveal;
    init(_props, cx) {
        this.tab = focused()?.tab;
        // A terminal to give the keyboard back to (see place).
        this.from = focused()?.terminal ? focused().pane : null;
        this.view = null;
        this.seen = new Map();
        this.width = null;
        this.opened = new Map();
        this.watches = new Map();
        this.handle = cx.focus_handle();
        this.scroll = ScrollHandle.new();
        // `herdr-app check` runs init for real: draw only, run no herdr-sim and start no timers.
        if (checking())
            return;
        cx.spawn(async (cx) => {
            for (;;) {
                if ((await nextCommand()) === "focus") {
                    this.handle.focus();
                    cx.notify();
                }
            }
        });
        // The first look is render's (looked is still null).
        // Only while its tab and the window are shown; otherwise render asks when they are again.
        cx.timer.every(POLL, (cx) => { if (this.shown())
            this.refresh(cx);
        else
            this.stale = true; });
    }
    // Its own pane: one of this mod's in the shown tab that no running copy has. panes() lists it
    // a little after init, or already at init when it was opened in a tab not shown then.
    // Its tab is the rails' tab.
    mine() {
        if (!this.pane) {
            const tab = focused()?.tab;
            const p = ours().find((p) => p.tab === tab && !claimed.has(p.pane));
            if (p) {
                claimed.add(p.pane);
                this.pane = p.pane;
                if (p.tab !== this.tab)
                    this.last = null;
                this.tab = p.tab;
            }
        }
        return this.pane ? panes().find((p) => p.pane === this.pane) : undefined;
    }
    // Once listed: copies already in its tab mean the key was a toggle off, so close them and
    // itself. Otherwise go to the tab's right edge: walk `pane.go right` from itself and, if a pane
    // is there, close and split that one instead (props.placed). The keyboard goes back where it was.
    // Through the CLI: focused() inside one task doesn't follow the commands it runs.
    // True when this copy stays.
    async place(me) {
        // Split here by a copy that moved itself: the copy beside it is that one, closing.
        if (props()?.placed)
            return true;
        const others = ours().filter((p) => p.tab === me.tab && p.pane !== me.pane && claimed.has(p.pane));
        if (others.length) {
            this.closing = true;
            for (const p of [...others, me])
                run("pane.close", { pane: p.pane });
            return false;
        }
        // The keyboard goes back to the terminal it opened from, if that is in its tab (a split into a
        // tab not shown starts the copy earlier, with another tab's focus); else to what has it now.
        const back = panes().some((p) => p.pane === this.from && p.tab === me.tab) ? this.from : focused()?.pane;
        const app = (command, args) => exec("herdr-app", ["do", command, JSON.stringify(args)]);
        const at = async () => JSON.parse((await exec("herdr-app", ["status"])).stdout).focused_pane;
        try {
            await app("pane.focus", { pane: me.pane });
            let edge = me.pane;
            for (let i = 0; i < 8; i++) {
                await app("pane.go", { direction: "right" });
                const f = await at();
                if (!f || f === edge)
                    break;
                edge = f;
            }
            if (edge !== me.pane) {
                // Closing this pane ends this task: the split and the focus go first. A split that
                // made no pane leaves the rails where they opened.
                const r = await app("pane.split", { direction: "right", pane: edge, mod: MOD, props: { ...(props() ?? {}), placed: true } });
                this.closing = r.code === 0 && Boolean(JSON.parse(r.stdout).pane);
            }
        }
        catch { /* left where it opened */ }
        if (back)
            await app("pane.focus", { pane: back }).catch(() => undefined);
        if (this.closing)
            run("pane.close", { pane: me.pane });
        return !this.closing;
    }
    shown() {
        return focused()?.tab === this.tab && window()?.visible !== false;
    }
    // The terminal focused in the rails' own tab, its pane and folder. Otherwise (the rails
    // focused, or another tab shown) the last one, or else the tab's first terminal.
    target() {
        // A closed terminal is not followed any more.
        if (this.last && !panes().some((p) => p.pane === this.last.pane && p.terminal === this.last.terminal))
            this.last = null;
        const f = focused();
        const pane = f?.terminal && f.tab === this.tab ? panes().find((p) => p.pane === f.pane)
            : this.last ? null : panes().find((p) => p.tab === this.tab && p.terminal);
        if (pane?.terminal)
            this.last = { terminal: pane.terminal, pane: pane.pane, tab: pane.tab, cwd: pane.cwd ?? f?.cwd };
        return this.last ?? {};
    }
    refresh(cx) {
        if (checking() || this.closing)
            return;
        if (this.busy) {
            this.again = true;
            return;
        }
        this.busy = true;
        const target = this.target(), { terminal, cwd } = target, context = JSON.stringify(target);
        cx.spawn(async (cx) => {
            try {
                // A remote terminal (machine/t1) has its transcripts and checkout on that machine: not read.
                const local = Boolean(terminal) && !terminal.includes("/");
                const app = local ? agents().find((a) => a.address === terminal)?.app : null;
                const claude = app === "claude-code", codex = app === "codex";
                const title = codex ? terminals().find((t) => t.address === terminal)?.title : null;
                // The claude process; `hc get` run from a mod never returns, terminals() has it.
                const pid = claude ? terminals().find((t) => t.address === terminal)?.foreground?.pid : null;
                const args = ["--rails-json", ...(title ? ["--codex-title", title] : []), ...(pid ? ["--pid", String(pid)] : []), ...(local && cwd ? ["--cwd", cwd] : [])];
                const r = await exec(bin(), args);
                if (r.code !== 0)
                    throw new Error((r.stderr || r.stdout).trim() || `herdr-sim exited ${r.code}`);
                if (JSON.stringify(this.target()) !== context)
                    return;
                this.view = { agent: claude || codex, data: parse(r.stdout), context };
                this.seen.delete(context);
                this.seen.set(context, this.view);
                if (this.seen.size > SEEN)
                    this.seen.delete(this.seen.keys().next().value);
                this.error = null;
                // Watch the terminal's folder and the checkouts with changes, outermost only.
                const dirs = [...new Set([...(local && cwd ? [cwd] : []), ...this.view.data.changes.map((c) => c.top)])];
                this.watch(dirs.filter((d) => !dirs.some((o) => o !== d && d.startsWith(`${o}/`))), cx);
            }
            catch (e) {
                this.error = e instanceof Error ? e.message : String(e);
            }
            finally {
                this.busy = false;
                cx.notify();
                if (this.again) {
                    this.again = false;
                    this.refresh(cx);
                }
            }
        });
    }
    // Keeps the watches on `dirs`: a file change there asks again once changes settle.
    // A watch that fails (Herdr's 64-folder limit) is left to the poll.
    watch(dirs, cx) {
        for (const [dir, w] of this.watches)
            if (!dirs.includes(dir)) {
                this.watches.delete(dir);
                w.cancel();
            }
        for (const dir of dirs) {
            if (this.watches.has(dir))
                continue;
            let w = watchFolder(dir);
            this.watches.set(dir, w);
            cx.spawn(async (cx) => {
                for (;;) {
                    let paths;
                    try {
                        paths = await w;
                    }
                    catch {
                        if (this.watches.get(dir) === w)
                            this.watches.delete(dir);
                        return;
                    }
                    if (this.watches.get(dir) !== w)
                        return;
                    if (paths.some((p) => !noise(dir, p)))
                        this.changed(cx);
                    w = watchFolder(dir);
                    this.watches.set(dir, w);
                }
            });
        }
    }
    // Files changed: ask again after SETTLE, once however many changes come meanwhile.
    changed(cx) {
        if (!this.shown()) {
            this.stale = true;
            return;
        }
        if (this.settling)
            return;
        this.settling = true;
        const settle = cx.timer.every(SETTLE, (cx) => { settle.cancel(); this.settling = false; this.refresh(cx); });
    }
    // A terminal right of the session's: herdr-sim's diff view, or a task's log. A row
    // whose pane is still open goes there instead of opening another.
    split(source, argv) {
        const had = this.opened.get(source);
        if (had && panes().some((p) => p.pane === had)) {
            run("pane.focus", { pane: had });
            return;
        }
        const pane = this.last?.pane;
        // The CLI prints the new pane, which run() doesn't return.
        exec("herdr-app", ["do", "pane.split", JSON.stringify({ direction: "right", ...(pane ? { pane } : {}), argv })])
            .then((r) => { const id = JSON.parse(r.stdout).pane; if (id)
            this.opened.set(source, id); })
            .catch(() => undefined);
    }
    openDiff(source) {
        this.split(source, ["env", `HERDR_SIM_DIFF_SOURCE=${source}`, bin(), "--diff-pane"]);
    }
    openLog(task) {
        if (task.output)
            this.split(`log:${task.id}`, ["tail", "-n", "+1", "-f", task.output]);
    }
    // The session's tasks, newest first: running ones, and the finished ones folded under one row.
    tasks() {
        const all = [...(this.current?.data.tasks ?? [])].reverse();
        return { running: all.filter((t) => !t.status), done: all.filter((t) => t.status) };
    }
    // The rows in the order they're drawn, for the keys.
    items() {
        const d = this.current?.data;
        if (!d)
            return [];
        const pr = (p) => ({ key: p.url, open: () => openUrl(p.url), diff: () => this.openDiff(`pr:${p.url}`) });
        const task = (t) => ({ key: `task-${t.id}`, open: () => this.openLog(t) });
        const { running, done } = this.tasks();
        return [
            ...d.changes.map((c) => ({ key: c.top, open: () => this.openDiff(`checkout:${c.top}`), diff: () => this.openDiff(`checkout:${c.top}`) })),
            ...(d.branch ? [pr(d.branch)] : []),
            ...d.prs.map(pr),
            ...running.map(task),
            ...(done.length ? [{ key: "done", open: () => this.toggleDone() }] : []),
            ...(this.showDone ? done.map(task) : []),
        ];
    }
    // Folds or unfolds the finished tasks; a selection inside them moves to their row.
    toggleDone() {
        if (this.showDone && this.selected?.startsWith("task-") && this.tasks().done.some((t) => `task-${t.id}` === this.selected))
            this.selected = "done";
        this.showDone = !this.showDone;
    }
    // The selected row among those shown: the chosen one, or the first. Highlight and keys both use it.
    chosen(items) {
        return items.some((i) => i.key === this.selected) ? this.selected : items[0]?.key ?? null;
    }
    // j/k, gg/G, Enter, d; Escape back to the terminal; q closes the rails.
    key(e, cx) {
        const items = this.items(), chosen = this.chosen(items), at = Math.max(0, items.findIndex((i) => i.key === chosen));
        const select = (i) => { this.selected = items[Math.min(Math.max(i, 0), items.length - 1)]?.key ?? null; };
        const g = this.pendingG;
        this.pendingG = false;
        switch (e.keystroke) {
            case "j":
            case "down":
                select(at + 1);
                break;
            case "k":
            case "up":
                select(at - 1);
                break;
            case "g":
                if (g)
                    select(0);
                else
                    this.pendingG = true;
                break;
            case "shift-g":
                select(items.length - 1);
                break;
            case "enter":
                items[at]?.open();
                break;
            case "d":
                items[at]?.diff?.();
                break;
            case "q":
                run("pane.close", {});
                break;
            case "escape":
                run("pane.go", { direction: "left" });
                break;
            default: return;
        }
        this.reveal = true;
        cx.stop_propagation();
        cx.notify();
    }
    // A section's title: the first one at the top, each later one under a rule, as Claude Code's rail.
    heading(label, t, first = false) {
        return v_flex().flex_none()
            .when(!first, (e) => e.child(div().mx(10).mt(10).h(1).bg(t.border)))
            .child(div().px(10).pt(first ? 8 : 14).pb(6).text_size(14).font_semibold().text_color(t.foreground).child(label));
    }
    empty(text, t) {
        return div().px(10).py(6).text_size(12).text_color(t.dim).child(text);
    }
    // An Environment row: one of Herdr's shipped line icons (a linked mod can't draw its own),
    // the value, and a dim note after it.
    // Hovered, the row lights up and a tooltip names what it is, with the whole value.
    fact(icon, label, value, t, note) {
        return h_flex().id(`fact-${icon}`).flex_none().px(10).py(5).gap(10).items_center().rounded(7)
            .hover((s) => s.bg(t.hover)).tooltip(`${label}: ${note ? `${value} · ${note}` : value}`)
            .child(svg(`mods/workspace-chrome/${icon}.svg`).flex_none().size(15).text_color(t.muted))
            .child(h_flex().flex_1().min_w(0).gap(6).items_center()
            .child(div().min_w(0).truncate().text_color(t.foreground).child(value))
            .when(Boolean(note), (e) => e.child(div().flex_none().text_color(t.dim).child(`· ${note}`))));
    }
    change(c, t) {
        const [added, removed] = splitDiff(c.diff);
        return h_flex().id(`change-${c.top}`).flex_none().px(10).py(7).gap(8).items_center().rounded(7).cursor_pointer()
            .when(this.marked(c.top), (e) => e.bg(t.selected)).hover((s) => s.bg(t.hover)).on_click(() => this.openDiff(`checkout:${c.top}`))
            .child(div().flex_none().text_color(t.dim).child("±"))
            .child(div().min_w(0).truncate().text_color(t.foreground).child(c.repo ?? c.top))
            .when(Boolean(c.branch), (e) => e.child(div().min_w(0).truncate().text_size(11).text_color(t.dim).child(c.branch)))
            .child(div().flex_1())
            .when(!added && !removed, (e) => e.child(div().text_size(11).text_color(t.dim).child("Changed")))
            .when(Boolean(added), (e) => e.child(div().flex_none().text_size(11).text_color(t.ansi2).child(added)))
            .when(Boolean(removed), (e) => e.child(div().flex_none().text_size(11).text_color(t.ansi1).child(removed.replace("-", "−"))));
    }
    // A PR: its state's dot and title, then `repo #N +a −d`, and a ⋯ menu (Diff, Open in browser).
    row(p, t) {
        const state = STATES[stateOf(p)] ?? { label: p.state, color: t.dim };
        const name = repoOf(p.url).split("/")[1] ?? "";
        const open = this.menu === p.url;
        const action = (id, label, act) => div().id(`${id}-${p.url}`).px(8).py(4).rounded(5).text_size(12).text_color(t.foreground).cursor_pointer()
            .hover((s) => s.bg(t.raised)).on_click((_e, cx) => { cx.stop_propagation(); this.menu = null; act(); cx.notify(); }).child(label);
        return v_flex().id(`pr-${p.url}`).flex_none().px(10).py(7).gap(3).rounded(7).cursor_pointer()
            .when(this.marked(p.url), (e) => e.bg(t.selected)).hover((s) => s.bg(t.hover)).on_click(() => openUrl(p.url))
            .child(h_flex().gap(8).items_center()
            .child(div().flex_none().size(8).rounded(4).bg(state.color))
            .child(div().flex_1().min_w(0).truncate().text_color(t.foreground).child(p.title))
            .child(div().id(`menu-${p.url}`).flex_none().px(6).rounded(5).text_color(t.muted)
            .hover((s) => s.bg(t.raised).text_color(t.foreground))
            .on_click((_e, cx) => { cx.stop_propagation(); this.menu = open ? null : p.url; cx.notify(); })
            .child("⋯")))
            .child(h_flex().pl(16).gap(6).items_center().text_size(11).text_color(t.dim)
            .child(div().min_w(0).truncate().child(`${name} #${p.number}`))
            .child(div().flex_none().text_color(t.ansi2).child(`+${p.additions}`))
            .child(div().flex_none().text_color(t.ansi1).child(`−${p.deletions}`))
            .when(p.approved, (e) => e.child(div().flex_none().text_color(t.ansi2).child("✓"))))
            .when(open, (e) => e.child(h_flex().pl(12).gap(2)
            .child(action("diff", "Diff", () => this.openDiff(`pr:${p.url}`)))
            .child(action("browser", "Open in browser", () => openUrl(p.url)))));
    }
    // A task: whether it runs, what kind, its title, and how long ago it started.
    // A Claude Code command opens its log; an agent only shows.
    task(task, t, now) {
        const log = task.kind === "bash" && Boolean(task.output), failed = Boolean(task.status) && task.status !== "completed";
        const icon = !task.status
            ? svg("mods/workspace-chrome/spinner.svg").size(12).text_color(t.working).spin(900)
            : div().text_size(11).text_color(failed ? t.ansi1 : t.dim).child(failed ? "✕" : "✓");
        return h_flex().id(`task-${task.id}`).flex_none().px(10).py(6).gap(8).items_center().rounded(7)
            .when(this.marked(`task-${task.id}`), (e) => e.bg(t.selected))
            .when(log, (e) => e.cursor_pointer().hover((s) => s.bg(t.hover)).on_click(() => this.openLog(task)))
            .child(div().flex_none().w(12).flex().justify_center().child(icon))
            .child(div().flex_none().text_size(11).text_color(t.dim).child(task.kind === "bash" ? "$" : "◆"))
            .child(div().flex_1().min_w(0).truncate().text_color(task.status ? t.dim : t.foreground).child(task.title))
            .child(div().flex_none().text_size(11).text_color(t.dim).child(ago(task.started, now)));
    }
    // The selected row shows while the rails have the keyboard (the first row until one is chosen).
    marked(key) {
        return key === this.mark;
    }
    render(cx) {
        // A new pane is listed a little after init, which redraws it. Commands run in tasks (see Watch out).
        if (this.closing)
            return div();
        const me = this.mine();
        if (me && !this.placed && !checking()) {
            this.placed = true;
            cx.spawn(async (cx) => { this.ready = await this.place(me); cx.notify(); });
        }
        if (me && this.ready) {
            if (!this.named) {
                this.named = true;
                cx.spawn(async () => { run("pane.rename", { pane: me.pane, name: TITLE }); });
            }
            // WIDTH in one resize, once the first width is known. run("pane.resize") from a mod does nothing; the CLI does.
            // Widening takes from the pane it split, about as wide as the rails then: it keeps KEEP.
            const px = this.width ? Math.round(Math.max(this.width - WIDTH, Math.min(0, KEEP - this.width))) : 0;
            if (this.width && !this.fitted) {
                this.fitted = true;
                // Its left border moves right to narrow it, left to widen it.
                const move = { pane: me.pane, direction: px > 0 ? "right" : "left", px: Math.abs(px) };
                if (px)
                    cx.spawn(async () => { await exec("herdr-app", ["do", "pane.resize", JSON.stringify(move)]).catch(() => undefined); });
            }
        }
        // Left alone in its tab (every other pane closed), the rails close too: they follow nothing.
        // That close redraws this pane, so render sees it.
        if (me && panes().every((p) => p.tab !== this.tab || p.mod === MOD)) {
            this.closing = true;
            cx.spawn(async () => { run("pane.close", { pane: me.pane }); });
        }
        const t = theme();
        // Ask again when the focused terminal changes, when its agent starts or ends a turn
        // (files, PRs and tasks change then), and after polls skipped while hidden.
        const target = this.target(), context = JSON.stringify(target);
        const agent = target.terminal ? agents().find((a) => a.address === target.terminal) : null;
        // `since` alone: a done agent turning idle when looked at keeps it, and needs no look.
        const look = `${context} ${agent?.since}`;
        if (look !== this.looked || (this.stale && this.shown())) {
            this.stale = false;
            this.refresh(cx);
        }
        this.looked = look;
        // Rows show only for the target they were looked up for (its last look while a new one runs):
        // another terminal's never linger.
        this.current = this.view?.context === context ? this.view : this.seen.get(context) ?? null;
        this.mark = this.handle.is_focused() ? this.chosen(this.items()) : null;
        const v = this.current, d = v?.data, env = d?.environment, now = Date.now() / 1000;
        const { running, done } = this.tasks();
        const prs = d ? [...(d.branch ? [d.branch] : []), ...d.prs] : [];
        // The scroll area's children, in order; `at` notes where the marked row is, for scroll_to_item.
        const rows = [];
        let at = -1;
        const add = (el, key) => { if (key && this.marked(key))
            at = rows.length; rows.push(el); };
        if (this.error)
            add(div().px(10).py(4).text_size(11).text_color(t.ansi1).child(this.error));
        if (!v)
            add(this.empty("Looking at the focused terminal…", t));
        else {
            add(this.heading("Environment", t, true));
            if (env) {
                add(this.fact("folder", "Folder", env.folder ?? "", t, env.parent));
                if (env.branch)
                    add(this.fact("git-branch", "Branch", env.branch, t));
                if (env.repo)
                    add(this.fact("archive", "Repository", env.repo, t));
            }
            else
                add(this.empty("No local folder", t));
            add(this.heading("Changes", t));
            for (const c of d.changes)
                add(this.change(c, t), c.top);
            for (const p of prs)
                add(this.row(p, t), p.url);
            if (!d.changes.length && !prs.length)
                add(this.empty("No changes or PRs", t));
            add(this.heading("Background tasks", t));
            for (const task of running)
                add(this.task(task, t, now), `task-${task.id}`);
            if (done.length)
                add(h_flex().id("done").flex_none().px(10).py(6).gap(8).items_center().rounded(7).cursor_pointer()
                    .when(this.marked("done"), (e) => e.bg(t.selected)).hover((s) => s.bg(t.hover))
                    .on_click((_e, cx) => { this.toggleDone(); cx.notify(); })
                    .child(div().flex_none().w(12).text_size(11).text_color(t.dim).child(this.showDone ? "▾" : "▸"))
                    .child(div().text_size(12).text_color(t.dim).child(`${done.length} finished`)), "done");
            if (this.showDone)
                for (const task of done)
                    add(this.task(task, t, now), `task-${task.id}`);
            if (!running.length && !done.length)
                add(this.empty(!v.agent ? "Focus a Claude Code or Codex terminal to see its tasks"
                    : !d.session ? "No unique session found for this terminal" : "No background tasks", t));
        }
        // Only after a key: a click or a refresh leaves the scroll where the person put it.
        if (this.reveal && at >= 0)
            this.scroll.scroll_to_item(at);
        this.reveal = false;
        return v_flex().id(MOD).size_full().min_h(0).overflow_hidden().bg(t.background)
            .border_l(1).border_color(this.handle.is_focused() ? t.accent : t.border).text_color(t.foreground).text_size(13)
            .on_size_change((size, cx) => { if (!this.width && size.width > 0) {
            this.width = size.width / Number(settings()?.zoom ?? 1);
            cx.notify();
        } })
            // The pane's own header names it (pane.rename): no title row of its own.
            .track_focus(this.handle).on_key_down((e, cx) => this.key(e, cx))
            .child(v_flex().id("rails").flex_1().min_h(0).overflow_y_scrollbar().track_scroll(this.scroll).p(6).gap(1).children(rows));
    }
}
