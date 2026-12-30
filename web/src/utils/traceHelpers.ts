export interface AuditSortable {
  seq_id: number;
  action: string;
}

/** Picks the newest audit entry matching `action` strictly by `seq_id` descending. */
export function pickLatestAuditByAction<T extends AuditSortable>(
  audits: readonly T[] | undefined,
  action: string
): T | undefined {
  if (!audits || audits.length === 0) return undefined;
  return [...audits]
    .sort((a, b) => b.seq_id - a.seq_id)
    .find((a) => a.action === action);
}

/** Extracts the short model name recorded by `intel-orchestrator` in `draft_and_review.summary`. */
export function extractDraftModelLabel(summary?: string | null): string | undefined {
  if (!summary) return undefined;
  const full = summary.match(/模型\s+([^\s]+)/)?.[1];
  if (!full) return undefined;
  return full.split('/').pop();
}
