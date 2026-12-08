// Pure helpers, no herdr imports, so tests/ can run them under node.

/** A PR as `herdr-sim --rails-json` prints it. */
export interface Pr {
  url: string;
  number: string;
  title: string;
  state: string;
  draft: boolean;
  approved: boolean;
  additions: number;
  deletions: number;
}

/** A checkout with uncommitted changes, as `herdr-sim --rails-json` prints it. */
export interface Change {
  top: string;
  repo: string | null;
  /** Only for a linked worktree. */
  branch: string | null;
  /** "+12 -3", "+4" or "-2". */
  diff: string;
}

/** Where the terminal is: its folder, the folder's parent (`~/dev`), branch and `owner/name`. */
export interface Environment {
  folder: string | null;
  parent: string | null;
  branch: string | null;
  repo: string | null;
}

/** A background task of the session, as `herdr-sim --rails-json` prints it. */
export interface Task {
  id: string;
  /** "bash" (a Claude Code background command, with an output file) or "agent". */
  kind: "bash" | "agent";
  title: string;
  /** Unix seconds. */
  started: number;
  /** null while it runs. */
  status: string | null;
  output: string | null;
}

/** What `herdr-sim --rails-json` prints. */
export interface Rails {
  session: string | null;
  environment: Environment | null;
  changes: Change[];
  branch: Pr | null;
  prs: Pr[];
  tasks: Task[];
}

/** "owner/name" from a PR URL, or "". */
export function repoOf(url: string): string {
  return url.match(/github\.com\/([^/]+\/[^/]+)\/pull\//)?.[1] ?? "";
}

/** The state a row shows: a draft is its own, as on github.com. */
export function stateOf(pr: Pick<Pr, "state" | "draft">): string {
  return pr.draft && pr.state === "OPEN" ? "DRAFT" : pr.state;
}

/** A change's "+12 -3" as its added and removed parts, either possibly "". */
export function splitDiff(diff: string): [string, string] {
  const parts = diff.split(" ");
  return [parts.find((p) => p.startsWith("+")) ?? "", parts.find((p) => p.startsWith("-")) ?? ""];
}

/** How long ago `since` (Unix seconds) was, as the rails show it: "now", "6m", "2h", "3d". */
export function ago(since: number, now: number): string {
  const s = Math.max(0, Math.floor(now - since));
  if (s < 60) return "now";
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}
