import { useMemo, useState } from 'react';
import { GitCompare, Lock, X } from 'lucide-react';
import type { RunSummary } from '../types';

interface Props {
  runs: RunSummary[];
  initialA: string | null;
  onClose: () => void;
}

interface DiffLine {
  kind: 'same' | 'add' | 'del';
  text: string;
}

function computeLineDiff(a: string, b: string): DiffLine[] {
  const al = a.split('\n');
  const bl = b.split('\n');
  const max = Math.min(260, Math.max(al.length, bl.length));
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < al.length && j < bl.length && out.length < max * 2) {
    if (al[i] === bl[j]) {
      out.push({ kind: 'same', text: al[i] });
      i++;
      j++;
    } else if (j + 1 < bl.length && al[i] === bl[j + 1]) {
      out.push({ kind: 'add', text: bl[j] });
      j++;
    } else if (i + 1 < al.length && al[i + 1] === bl[j]) {
      out.push({ kind: 'del', text: al[i] });
      i++;
    } else {
      out.push({ kind: 'del', text: al[i] });
      out.push({ kind: 'add', text: bl[j] });
      i++;
      j++;
    }
  }
  while (i < al.length && out.length < max * 2) out.push({ kind: 'del', text: al[i++] });
  while (j < bl.length && out.length < max * 2) out.push({ kind: 'add', text: bl[j++] });
  return out;
}

export function ForkDiffModal({ runs, initialA, onClose }: Props) {
  const withArticles = useMemo(() => runs.filter((r) => Boolean(r.article?.markdown)), [runs]);
  const [idA, setIdA] = useState<string>(initialA && withArticles.some((r) => r.id === initialA) ? initialA : withArticles[0]?.id ?? '');
  const [idB, setIdB] = useState<string>(() => {
    const first = withArticles[0];
    const mate = withArticles.find((r) => r.id !== first?.id && r.evidence_bundle?.bundle_sha256 && r.evidence_bundle?.bundle_sha256 === first?.evidence_bundle?.bundle_sha256);
    return mate?.id ?? withArticles[1]?.id ?? '';
  });

  const runA = withArticles.find((r) => r.id === idA) ?? null;
  const runB = withArticles.find((r) => r.id === idB) ?? null;
  const sameBundle =
    Boolean(runA?.evidence_bundle?.bundle_sha256) &&
    runA?.evidence_bundle?.bundle_sha256 === runB?.evidence_bundle?.bundle_sha256;

  const lines = useMemo(
    () => (runA && runB ? computeLineDiff(runA.article?.markdown ?? '', runB.article?.markdown ?? '') : []),
    [runA, runB]
  );

  const timeOf = (r: RunSummary | null) =>
    r ? r.checkpoints.reduce((a, c) => a + (c.latency_ms || 0), 0) : 0;

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="diff-modal" onClick={(e) => e.stopPropagation()}>
        <div className="diff-head">
          <div className="diff-title">
            <GitCompare size={18} />
            <div>
              <h2>分叉对比（Fork Diff）</h2>
              <span>同一份冻结证据包下的双版本草稿与引用覆盖率对照</span>
            </div>
          </div>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭">
            <X size={18} />
          </button>
        </div>

        {withArticles.length < 2 ? (
          <div className="diff-empty">
            至少需要 2 个已生成草稿的任务才能对比。可在「不可变证据包」节点点击「分叉重写」零采集成本生成对照版。
          </div>
        ) : (
          <>
            <div className="diff-selectors">
              <label>
                <span>基准版本 A</span>
                <select value={idA} onChange={(e) => setIdA(e.target.value)}>
                  {withArticles.map((r) => (
                    <option key={r.id} value={r.id}>
                      {r.id.slice(0, 8)} · {r.article?.title?.slice(0, 22) || r.objective.slice(0, 22)}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                <span>对照版本 B</span>
                <select value={idB} onChange={(e) => setIdB(e.target.value)}>
                  {withArticles.map((r) => (
                    <option key={r.id} value={r.id}>
                      {r.id.slice(0, 8)} · {r.article?.title?.slice(0, 22) || r.objective.slice(0, 22)}
                    </option>
                  ))}
                </select>
              </label>
            </div>

            <div className={`diff-anchor ${sameBundle ? 'same' : 'diff'}`}>
              <Lock size={14} />
              {sameBundle ? (
                <span>
                  共享同一冻结证据包 <code>bundle_sha256: {runA?.evidence_bundle?.bundle_sha256.slice(0, 16)}…</code> · 0 采集成本 · 100% 同源对比
                </span>
              ) : (
                <span>两版本来自不同证据包（A: {runA?.evidence_bundle?.bundle_sha256.slice(0, 10) ?? '—'} vs B: {runB?.evidence_bundle?.bundle_sha256.slice(0, 10) ?? '—'}）</span>
              )}
            </div>

            <div className="diff-metrics tabular">
              <div>
                <span>引用覆盖率</span>
                <strong>
                  {Math.round((runA?.article?.citation_coverage ?? 0) * 100)}% → {Math.round((runB?.article?.citation_coverage ?? 0) * 100)}%
                </strong>
              </div>
              <div>
                <span>合法 / 虚构引用</span>
                <strong>
                  {runA?.article?.valid_citations.length ?? 0}/{runA?.article?.invalid_citations.length ?? 0} → {runB?.article?.valid_citations.length ?? 0}/{runB?.article?.invalid_citations.length ?? 0}
                </strong>
              </div>
              <div>
                <span>检查点耗时</span>
                <strong>
                  {(timeOf(runA) / 1000).toFixed(2)}s → {(timeOf(runB) / 1000).toFixed(2)}s
                </strong>
              </div>
              <div>
                <span>模型成本</span>
                <strong>
                  ${(runA?.cost_usd ?? 0).toFixed(4)} → ${(runB?.cost_usd ?? 0).toFixed(4)}
                </strong>
              </div>
            </div>

            <div className="diff-body">
              {lines.map((l, idx) => (
                <div key={idx} className={`diff-line ${l.kind}`}>
                  <span className="diff-sign">{l.kind === 'add' ? '+' : l.kind === 'del' ? '−' : ' '}</span>
                  <span>{l.text || ' '}</span>
                </div>
              ))}
            </div>
          </>
        )}
      </div>
    </div>
  );
}
