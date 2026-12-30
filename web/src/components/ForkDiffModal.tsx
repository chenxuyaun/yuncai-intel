import { useEffect, useMemo, useRef, useState } from 'react';
import { MergeView, unifiedMergeView } from '@codemirror/merge';
import { EditorState } from '@codemirror/state';
import { EditorView, lineNumbers } from '@codemirror/view';
import { markdown } from '@codemirror/lang-markdown';
import { GitCompare, Lock, X } from 'lucide-react';
import type { RunSummary } from '../types';

interface Props {
  runs: RunSummary[];
  initialA: string | null;
  onClose: () => void;
}

const cmLightTheme = EditorView.theme({
  '&': {
    fontSize: '12px',
    fontFamily: '"JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace',
    backgroundColor: '#FFFFFF',
    color: '#111827',
    height: '100%',
  },
  '.cm-scroller': {
    overflow: 'auto',
    lineHeight: '1.6',
  },
  '.cm-gutters': {
    backgroundColor: '#F8FAFC',
    borderRight: '1px solid #E2E8F0',
    color: '#94A3B8',
  },
  '.cm-changedLine': { backgroundColor: '#F0FDF4' },
  '.cm-deletedChunk': { backgroundColor: '#FEF2F2' },
  '.cm-changedText': { backgroundColor: '#BBF7D0' },
  '.cm-deletedText': { backgroundColor: '#FECACA' },
});

export function ForkDiffModal({ runs, initialA, onClose }: Props) {
  const withArticles = useMemo(() => runs.filter((r) => Boolean(r.article?.markdown)), [runs]);
  const [idA, setIdA] = useState<string>(
    initialA && withArticles.some((r) => r.id === initialA) ? initialA : withArticles[0]?.id ?? ''
  );
  const [idB, setIdB] = useState<string>(() => {
    const first = withArticles[0];
    const mate = withArticles.find(
      (r) =>
        r.id !== first?.id &&
        r.evidence_bundle?.bundle_sha256 &&
        r.evidence_bundle?.bundle_sha256 === first?.evidence_bundle?.bundle_sha256
    );
    return mate?.id ?? withArticles[1]?.id ?? '';
  });
  const [mode, setMode] = useState<'split' | 'unified'>(() =>
    typeof window !== 'undefined' && window.innerWidth < 768 ? 'unified' : 'split'
  );
  const mountRef = useRef<HTMLDivElement | null>(null);

  const runA = withArticles.find((r) => r.id === idA) ?? null;
  const runB = withArticles.find((r) => r.id === idB) ?? null;
  const sameBundle =
    Boolean(runA?.evidence_bundle?.bundle_sha256) &&
    runA?.evidence_bundle?.bundle_sha256 === runB?.evidence_bundle?.bundle_sha256;

  useEffect(() => {
    const el = mountRef.current;
    if (!el || !runA || !runB) return;
    el.innerHTML = '';

    const docA = runA.article?.markdown ?? '';
    const docB = runB.article?.markdown ?? '';

    if (mode === 'split') {
      const mv = new MergeView({
        a: {
          doc: docA,
          extensions: [
            lineNumbers(),
            markdown(),
            cmLightTheme,
            EditorView.lineWrapping,
            EditorState.readOnly.of(true),
            EditorView.editable.of(false),
          ],
        },
        b: {
          doc: docB,
          extensions: [
            lineNumbers(),
            markdown(),
            cmLightTheme,
            EditorView.lineWrapping,
            EditorState.readOnly.of(true),
            EditorView.editable.of(false),
          ],
        },
        diffConfig: { scanLimit: 500, timeout: 500 },
        collapseUnchanged: { margin: 2, minSize: 4 },
        parent: el,
      });
      return () => mv.destroy();
    } else {
      const uv = new EditorView({
        state: EditorState.create({
          doc: docB,
          extensions: [
            lineNumbers(),
            markdown(),
            cmLightTheme,
            EditorView.lineWrapping,
            EditorState.readOnly.of(true),
            EditorView.editable.of(false),
            unifiedMergeView({
              original: docA,
              diffConfig: { scanLimit: 500, timeout: 500 },
              collapseUnchanged: { margin: 2, minSize: 4 },
              mergeControls: false,
            }),
          ],
        }),
        parent: el,
      });
      return () => uv.destroy();
    }
  }, [runA, runB, mode]);

  const timeOf = (r: RunSummary | null) =>
    r ? r.checkpoints.reduce((a, c) => a + (c.latency_ms || 0), 0) : 0;

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="diff-modal wide" onClick={(e) => e.stopPropagation()}>
        <div className="diff-head">
          <div className="diff-title">
            <GitCompare size={18} />
            <div>
              <h2>分叉对比（Fork Diff · CodeMirror Merge）</h2>
              <span>同一份冻结证据包下的双版本草稿与引用覆盖率对照</span>
            </div>
          </div>
          <div style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
            <div className="lens-switch" role="tablist">
              <button type="button" className={`lens-btn ${mode === 'split' ? 'active' : ''}`} onClick={() => setMode('split')}>双栏 Split</button>
              <button type="button" className={`lens-btn ${mode === 'unified' ? 'active' : ''}`} onClick={() => setMode('unified')}>单栏 Unified</button>
            </div>
            <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭">
              <X size={18} />
            </button>
          </div>
        </div>

        {withArticles.length < 2 ? (
          <div className="diff-empty">
            至少需要 2 个已生成草稿的任务才能对比。可在「不可变证据包」节点点击「分叉」零采集成本生成对照版。
          </div>
        ) : (
          <>
            <div className="diff-selectors">
              <label>
                <span>基准版本 A</span>
                <select value={idA} onChange={(e) => setIdA(e.target.value)}>
                  {withArticles.map((r) => (
                    <option key={r.id} value={r.id}>
                      {r.id.slice(0, 8)} · {r.article?.title?.slice(0, 26) || r.objective.slice(0, 26)}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                <span>对照版本 B</span>
                <select value={idB} onChange={(e) => setIdB(e.target.value)}>
                  {withArticles.map((r) => (
                    <option key={r.id} value={r.id}>
                      {r.id.slice(0, 8)} · {r.article?.title?.slice(0, 26) || r.objective.slice(0, 26)}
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

            <div className="cm-merge-wrap" ref={mountRef} />
          </>
        )}
      </div>
    </div>
  );
}
