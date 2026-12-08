// Pure helpers, no herdr imports, so tests/ can run them under node.
/** "owner/name" from a PR URL, or "". */
export function repoOf(url) {
    return url.match(/github\.com\/([^/]+\/[^/]+)\/pull\//)?.[1] ?? "";
}
/** The state a row shows: a draft is its own, as on github.com. */
export function stateOf(pr) {
    return pr.draft && pr.state === "OPEN" ? "DRAFT" : pr.state;
}
/** A change's "+12 -3" as its added and removed parts, either possibly "". */
export function splitDiff(diff) {
    const parts = diff.split(" ");
    return [parts.find((p) => p.startsWith("+")) ?? "", parts.find((p) => p.startsWith("-")) ?? ""];
}
/** How long ago `since` (Unix seconds) was, as the rails show it: "now", "6m", "2h", "3d". */
export function ago(since, now) {
    const s = Math.max(0, Math.floor(now - since));
    if (s < 60)
        return "now";
    if (s < 3600)
        return `${Math.floor(s / 60)}m`;
    if (s < 86400)
        return `${Math.floor(s / 3600)}h`;
    return `${Math.floor(s / 86400)}d`;
}
