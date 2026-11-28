import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { agents, panes, focused, terminals, exec, run, layout, theme, props, shared, setShared, nextCommand, window } from "herdr";
import { repoOf, splitDiff, stateOf } from "./links.js";
// This folder's name, which the old PRs button also put in the shared `workspace.panels`.
const MOD = "sim-prs";
// The side panel stack's child this panel takes over: the tab bar's Changes button opens it.
const PANEL = "changes";
// The diff a row opened: the tab it opened in, when, and whether its pane has shown yet.
const DIFF = "sim-prs.diff";
// A request for the panel to take the keyboard (cmd-shift-c opening it, a diff closing):
// the keys block can't focus another copy, so it leaves the time here.
const FOCUS = "sim-prs.focus";
// How often the shown panel asks again. herdr-sim keeps PR details between runs
// (open ones 30 s, merged and closed 10 min), so most asks cost no GitHub call.
const POLL = 10000;
// A diff whose pane hasn't shown by then failed to start: the panel comes back anyway.
const DIFF_START = 10000;
// GitHub's own state colours, so they read the same in every theme.
const STATES = {
    OPEN: { label: "Open", color: "#238636" },
    DRAFT: { label: "Draft", color: "#6e7681" },
    MERGED: { label: "Merged", color: "#8957e5" },
    CLOSED: { label: "Closed", color: "#da3633" },
};
function find(node, id) {
    if (node?.id === id)
        return node;
    for (const child of node?.children ?? []) {
        const found = find(child, id);
        if (found)
            return found;
    }
    return null;
}
// The side panel is open on this panel.
function showing() {
    const root = layout(), panel = find(root, "panel");
    return Boolean(panel) && !panel.hidden && find(root, "panel-body")?.active === PANEL;
}
// As one of the side panels beside Files, only the one shown works.
// Anywhere else (a pane of its own) it always works.
function hidden() {
    const body = find(layout(), "panel-body");
    return Boolean(body?.children?.some((c) => c.content?.mod === MOD)) && !showing();
}
// Opens the panel on Changes with the keyboard in it.
function open() {
    run("layout.select", { stack: "panel-body", child: PANEL });
    run("layout.show", { id: "panel" });
    setShared(FOCUS, Date.now());
}
// herdr-sim's diff view, in a terminal of its own.
const isDiff = (t) => [...(t.argv ?? []), ...(t.foreground?.argv ?? [])].includes("--diff-pane");
// herdr-sim before --prs-json fails on the flag; one older still prints nothing.
function parse(stdout) {
    try {
        return JSON.parse(stdout);
    }
    catch {
        throw new Error("herdr-sim doesn't know --prs-json: update it");
    }
}
function openUrl(url) {
    if (window()?.platform === "windows") {
        exec("explorer", [url]).catch(() => undefined);
        return;
    }
    exec("sh", ["-c", 'xdg-open "$1" >/dev/null 2>&1 || open "$1"', "sh", url]).catch(() => undefined);
}
// The Changes panel (follows the focused terminal), or, with props { keys: true }, a block
// that draws nothing but is always shown, so it gets `sim-prs.toggle` and sees a diff close.
// The work is herdr-sim's (`--prs-json`, `--diff-pane`): this draws what it prints.
// props { bin } names the binary when it isn't `herdr-sim` on PATH.
export default class SimPrs extends View {
    keys;
    last;
    shownContext;
    view;
    error;
    busy;
    again;
    handle;
    selected;
    pendingG;
    focusedAt;
    init(_props, cx) {
        // init's first argument isn't the block's props: props() is.
        if (props()?.keys) {
            this.keys = true;
            // The old PRs button put this here; left in, the tab bar restores a child that is gone.
            // Dropping it once left [], and the tab bar restores (and shows buttons for) only what
            // this lists: it becomes Changes, and an empty list goes so the tab bar's default applies.
            const panels = shared("workspace.panels");
            if (panels?.includes(MOD) || panels?.length === 0) {
                const kept = [...new Set(panels.map((p) => (p === MOD ? PANEL : p)))];
                setShared("workspace.panels", kept.length ? kept : null);
            }
            cx.spawn(async (cx) => {
                for (;;) {
                    if ((await nextCommand()) !== "toggle")
                        continue;
                    if (showing())
                        run("layout.hide", { id: "panel" });
                    else
                        open();
                    cx.notify();
                }
            });
            return;
        }
        this.view = null;
        // pane.go (cmd-alt-arrows) hands the panel the keyboard with "focus" (mod.json focusable).
        this.handle = cx.focus_handle();
        this.focusedAt = Date.now();
        cx.spawn(async (cx) => {
            for (;;) {
                if ((await nextCommand()) === "focus") {
                    this.handle.focus();
                    cx.notify();
                }
            }
        });
        this.refresh(cx);
        cx.timer.every(POLL, (cx) => { if (!hidden())
            this.refresh(cx); });
    }
    // The focused terminal, its pane and folder. A focused mod pane keeps the last.
    target() {
        const f = focused(), pane = f?.pane ? panes().find((p) => p.pane === f.pane) : null;
        if (f?.terminal)
            this.last = { terminal: f.terminal, pane: f.pane ?? undefined, cwd: pane?.cwd ?? f.cwd, branch: pane?.branch ?? null };
        return this.last ?? {};
    }
    refresh(cx) {
        if (this.busy) {
            this.again = true;
            return;
        }
        this.busy = true;
        const target = this.target(), { terminal, cwd, branch } = target, context = JSON.stringify(target);
        cx.spawn(async (cx) => {
            try {
                // A remote terminal (machine/t1) has its transcripts and checkout on that machine: not read.
                const local = Boolean(terminal) && !terminal.includes("/");
                const app = local ? agents().find((a) => a.address === terminal)?.app : null;
                const claude = app === "claude-code", codex = app === "codex";
                const title = codex ? terminals().find((t) => t.address === terminal)?.title : null;
                // The claude process; `hc get` run from a mod never returns, terminals() has it.
                const pid = claude ? terminals().find((t) => t.address === terminal)?.foreground?.pid : null;
                const args = ["--prs-json", ...(title ? ["--codex-title", title] : []), ...(pid ? ["--pid", String(pid)] : []), ...(local && cwd ? ["--cwd", cwd] : [])];
                const r = await exec(props()?.bin ?? "herdr-sim", args);
                if (r.code !== 0)
                    throw new Error((r.stderr || r.stdout).trim() || `herdr-sim exited ${r.code}`);
                if (JSON.stringify(this.target()) !== context)
                    return;
                this.view = { agent: claude || codex, branch, data: parse(r.stdout) };
                this.error = null;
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
    // The diff takes the panel's room, right of the terminal, as in the terminal Herdr;
    // leaving it brings the panel back (watchDiff).
    openDiff(source) {
        const pane = this.last?.pane;
        setShared(DIFF, { tab: panes().find((p) => p.pane === pane)?.tab ?? null, at: Date.now(), seen: false });
        run("layout.hide", { id: "panel" });
        run("pane.split", {
            direction: "right", ...(pane ? { pane } : {}),
            argv: ["env", `HERDR_SIM_DIFF_SOURCE=${source}`, props()?.bin ?? "herdr-sim", "--diff-pane"],
        });
    }
    // On the keys block: once the diff's pane has shown and gone again, open the panel.
    watchDiff() {
        const d = shared(DIFF);
        if (!d)
            return;
        const shown = terminals().some((t) => isDiff(t) && panes().some((p) => p.terminal === t.address && (!d.tab || p.tab === d.tab)));
        if (shown && !d.seen)
            setShared(DIFF, { ...d, seen: true });
        else if (!shown && (d.seen || Date.now() - d.at > DIFF_START)) {
            setShared(DIFF, null);
            open();
        }
    }
    // The rows in the order they're drawn, for the keys.
    items() {
        const d = this.view?.data;
        if (!d)
            return [];
        const pr = (p) => ({ key: p.url, open: () => openUrl(p.url), pr: () => openUrl(p.url), diff: () => this.openDiff(`pr:${p.url}`) });
        return [
            ...d.changes.map((c) => ({ key: c.top, open: () => this.openDiff(`checkout:${c.top}`), diff: () => this.openDiff(`checkout:${c.top}`) })),
            ...(d.branch ? [pr(d.branch)] : []),
            ...d.prs.map(pr),
        ];
    }
    // Herdr-sim's Changes keys: j/k, gg/G, Enter, p, d; Escape back to the terminal.
    key(e, cx) {
        const items = this.items(), at = Math.max(0, items.findIndex((i) => i.key === this.selected));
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
            case "p":
                items[at]?.pr?.();
                break;
            case "d":
                items[at]?.diff?.();
                break;
            case "escape":
                run("pane.go", { direction: "left" });
                break;
            default: return;
        }
        cx.stop_propagation();
        cx.notify();
    }
    heading(label, t) {
        return div().flex_none().px(10).pt(10).pb(4).text_size(11).font_semibold().text_color(t.dim).child(label);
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
    row(p, t) {
        const state = STATES[stateOf(p)] ?? { label: p.state, color: t.dim };
        return v_flex().id(`pr-${p.url}`).flex_none().px(10).py(7).gap(4).rounded(7).cursor_pointer()
            .when(this.marked(p.url), (e) => e.bg(t.selected)).hover((s) => s.bg(t.hover)).on_click(() => openUrl(p.url))
            .child(h_flex().gap(8).items_start()
            .child(div().flex_none().h(18).px(7).flex().items_center().rounded(9).bg(state.color)
            .text_size(10).font_semibold().text_color("#ffffff").child(state.label))
            .child(div().flex_1().min_w(0).text_color(t.foreground).child(p.title)))
            .child(h_flex().gap(8).items_center().text_size(11).text_color(t.dim)
            .child(div().min_w(0).truncate().child(`${repoOf(p.url)}#${p.number}`))
            .child(div().flex_none().text_color(t.ansi2).child(`+${p.additions}`))
            .child(div().flex_none().text_color(t.ansi1).child(`−${p.deletions}`))
            .when(p.approved, (e) => e.child(div().flex_none().text_color(t.ansi2).child("✓ Approved")))
            .child(div().flex_1())
            .child(div().id(`diff-${p.url}`).flex_none().px(6).rounded(5).text_color(t.muted)
            .hover((s) => s.bg(t.raised).text_color(t.foreground))
            .on_click((_e, cx) => { cx.stop_propagation(); this.openDiff(`pr:${p.url}`); })
            .child("Diff")));
    }
    // The selected row shows while the panel has the keyboard (the first row until one is chosen).
    marked(key) {
        if (!this.handle?.is_focused())
            return false;
        return key === (this.selected ?? this.items()[0]?.key);
    }
    render(cx) {
        if (this.keys) {
            this.watchDiff();
            return div();
        }
        const t = theme();
        const asked = shared(FOCUS) ?? 0;
        // Not from render: the keyboard moves in a task, once this frame is drawn.
        if (asked > this.focusedAt && showing()) {
            this.focusedAt = asked;
            cx.spawn(async () => { this.handle.focus(); });
        }
        // Ask again when the panel comes back into view or the focused terminal changes.
        const context = hidden() ? null : JSON.stringify(this.target());
        if (context && context !== this.shownContext)
            this.refresh(cx);
        this.shownContext = context;
        const v = this.view, empty = (text) => div().px(16).py(14).text_size(12).text_center().text_color(t.dim).child(text);
        return v_flex().id(MOD).size_full().min_h(0).rounded(10).overflow_hidden().bg(t.background).border_1()
            .border_color(this.handle.is_focused() ? t.accent : t.border).text_color(t.foreground).text_size(13)
            .track_focus(this.handle).on_key_down((e, cx) => this.key(e, cx))
            .child(h_flex().h(42).flex_none().px(14).gap(8).items_center().border_b(1).border_color(t.border)
            .child(div().font_semibold().child("Changes"))
            .child(div().flex_1().min_w(0).text_size(11).text_color(t.dim).text_right().truncate().child(v?.branch ?? ""))
            .child(div().size(12).flex_none().when(this.busy, (e) => e.child(svg("mods/workspace-chrome/spinner.svg").size(12).text_color(t.working).spin(900)))))
            .child(v_flex().id("changes-list").flex_1().min_h(0).overflow_y_scrollbar().p(6).gap(1)
            .when(Boolean(this.error), (e) => e.child(div().px(10).py(4).text_size(11).text_color(t.ansi1).child(this.error)))
            .when(!v, (e) => e.child(empty("Looking at the focused terminal…")))
            .when(Boolean(v), (e) => e
            .child(this.heading("Uncommitted", t))
            .when(v.data.changes.length > 0, (e) => e.children(v.data.changes.map((c) => this.change(c, t))))
            .when(!v.data.changes.length, (e) => e.child(empty("No uncommitted changes")))
            .child(this.heading("This branch", t))
            .child(v.data.branch ? this.row(v.data.branch, t) : empty(v.branch ? "No PR for this branch" : "Not on a git branch"))
            .child(this.heading("This session", t))
            .when(v.data.prs.length > 0, (e) => e.children(v.data.prs.map((p) => this.row(p, t))))
            .when(!v.data.prs.length, (e) => e.child(empty(!v.agent ? "Focus a Claude Code or Codex terminal to see the PRs its session touched"
            : !v.data.session ? "No unique session found for this terminal"
                : v.data.branch ? "No other PRs in this session" : "This session hasn't touched a PR yet")))));
    }
}
