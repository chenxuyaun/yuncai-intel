import { useCallback, useEffect, useState } from 'react';
import { RefreshCw, Save } from 'lucide-react';

interface RuntimePolicy {
  schema_version: number;
  policy_version: number;
  author_name: string;
  public_base_url: string | null;
  search_provider_id: string | null;
  default_max_sources: number;
  max_sources_limit: number;
  decompose_max_chunks: number;
  decompose_chunk_size: number;
  image_max_batch: number;
  default_budget_max_turns: number;
  default_budget_max_tool_calls: number;
  default_budget_max_tokens: number;
  default_budget_max_cost_usd: number;
  auto_revise_max_rounds: number;
  auto_generate_cover: boolean;
  writer_prompt: string;
  writer_temperature: number;
  fork_temperature: number;
  reviewer_prompt: string;
  reviewer_temperature: number;
  reviser_prompt: string;
  reviser_temperature: number;
  decompose_prompt: string;
  decompose_temperature: number;
  assistant_prompt: string;
  assistant_temperature: number;
  image_expand_prompt: string;
  image_expand_temperature: number;
  derive_xhs_prompt: string;
  derive_x_prompt: string;
  derive_temperature: number;
}

interface SearchCandidate {
  id: string;
  display_name: string;
  provider_key: string;
  has_key: boolean;
}

interface Props {
  onUpdated: () => void;
}

const PROMPT_FIELDS: {
  key: keyof RuntimePolicy;
  tempKey?: keyof RuntimePolicy;
  label: string;
  hint: string;
}[] = [
  { key: 'writer_prompt', tempKey: 'writer_temperature', label: '主笔 Agent（WRITER）', hint: '长文成稿风格与引用规则；分叉温度可在下方单独调' },
  { key: 'reviewer_prompt', tempKey: 'reviewer_temperature', label: '审校 Agent（REVIEWER）', hint: 'Ed25519 前置事实边界与去 AI 味复核（需输出 JSON）' },
  { key: 'reviser_prompt', tempKey: 'reviser_temperature', label: '修订编辑（REVISER）', hint: '按审校问题清单自动改稿' },
  { key: 'decompose_prompt', tempKey: 'decompose_temperature', label: '解构抽取（DECOMPOSE）', hint: 'intel-decomposer 抽取实体/指标/论断（需输出 JSON）' },
  { key: 'assistant_prompt', tempKey: 'assistant_temperature', label: '对话助手（ASSISTANT）', hint: '右侧聊天助手口吻与准则' },
  { key: 'image_expand_prompt', tempKey: 'image_expand_temperature', label: '生图扩写（IMAGE_EXPAND）', hint: 'image_batch 多张视觉提示词扩写（需输出 JSON）' },
  { key: 'derive_xhs_prompt', tempKey: 'derive_temperature', label: '小红书派生', hint: '派生图文 JSON 提示词' },
  { key: 'derive_x_prompt', label: 'X 线程派生', hint: '派生推文 JSON 提示词（共用 derive temperature）' },
];

export function PolicyPanel({ onUpdated }: Props) {
  const [policy, setPolicy] = useState<RuntimePolicy | null>(null);
  const [candidates, setCandidates] = useState<SearchCandidate[]>([]);
  const [saving, setSaving] = useState(false);
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);

  const load = useCallback(async () => {
    const res = await fetch('/api/v1/settings/policy');
    if (res.ok) {
      const d = await res.json();
      setPolicy(d.policy ?? null);
      setCandidates(d.search_candidates ?? []);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  if (!policy) {
    return <div className="insp-empty" style={{ padding: 16 }}>正在加载策略与提示词…</div>;
  }

  const update = <K extends keyof RuntimePolicy>(k: K, v: RuntimePolicy[K]) => {
    setPolicy((p) => (p ? { ...p, [k]: v } : p));
  };

  const handleSave = async () => {
    setSaving(true);
    setNote(null);
    try {
      const res = await fetch('/api/v1/settings/policy', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(policy),
      });
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      setPolicy(d.policy);
      setNote({ ok: true, text: `已保存策略 v${d.policy.policy_version} 并通过 NATS 广播热更新（免重启生效）` });
      onUpdated();
    } catch (e) {
      setNote({ ok: false, text: e instanceof Error ? e.message : '保存失败' });
    } finally {
      setSaving(false);
    }
  };

  const handleReset = async () => {
    setSaving(true);
    setNote(null);
    try {
      const res = await fetch('/api/v1/settings/policy/reset', { method: 'POST' });
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      setPolicy(d.policy);
      setNote({ ok: true, text: `已恢复全部默认提示词与参数（v${d.policy.policy_version}）` });
      onUpdated();
    } catch (e) {
      setNote({ ok: false, text: e instanceof Error ? e.message : '重置失败' });
    } finally {
      setSaving(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
      <div className="insp-invariant-box" style={{ fontSize: 11.5 }}>
        <span>
          存 <code>.secrets/runtime_policy.json</code>（v{policy.policy_version}），修改后立即热同步到 4 个服务，无需重编译或重启。
        </span>
      </div>

      {note && (
        <div className={`insp-invariant-box ${note.ok ? 'ok' : ''}`} style={{ color: note.ok ? '#166534' : '#B91C1C', fontSize: 11.5 }}>
          {note.text}
        </div>
      )}

      <div className="mc-adv-box">
        <strong style={{ fontSize: 12.5 }}>渠道、搜索源与默认参数</strong>
        <div className="mc-grid-2">
          <label className="mc-field">
            <span>公众号默认作者名</span>
            <input className="insp-input" value={policy.author_name} onChange={(e) => update('author_name', e.target.value)} />
          </label>
          <label className="mc-field">
            <span>搜索 / 抓取供应商</span>
            <select
              className="insp-input"
              value={policy.search_provider_id ?? ''}
              onChange={(e) => update('search_provider_id', e.target.value || null)}
            >
              <option value="">自动（优先 DeepSeek）</option>
              {candidates.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.display_name}（{c.id}{c.has_key ? '' : ' · 未配Key'}）
                </option>
              ))}
            </select>
          </label>
        </div>
        <label className="mc-field">
          <span>公网基础 URL（可选，留空用 GATEWAY_BIND_ADDR）</span>
          <input
            className="insp-input"
            placeholder="例如：https://intel.example.com"
            value={policy.public_base_url ?? ''}
            onChange={(e) => update('public_base_url', e.target.value.trim() ? e.target.value : null)}
          />
        </label>
        <div className="mc-grid-2">
          <label className="mc-field">
            <span>默认采集来源数</span>
            <input className="insp-input tabular" type="number" min={1} max={20} value={policy.default_max_sources} onChange={(e) => update('default_max_sources', Number(e.target.value))} />
          </label>
          <label className="mc-field">
            <span>最大采集上限 (1–20)</span>
            <input className="insp-input tabular" type="number" min={1} max={20} value={policy.max_sources_limit} onChange={(e) => update('max_sources_limit', Number(e.target.value))} />
          </label>
          <label className="mc-field">
            <span>长文解构最大分块数</span>
            <input className="insp-input tabular" type="number" min={1} max={24} value={policy.decompose_max_chunks} onChange={(e) => update('decompose_max_chunks', Number(e.target.value))} />
          </label>
          <label className="mc-field">
            <span>解构分块字符数</span>
            <input className="insp-input tabular" type="number" min={400} max={4000} step={100} value={policy.decompose_chunk_size} onChange={(e) => update('decompose_chunk_size', Number(e.target.value))} />
          </label>
          <label className="mc-field">
            <span>单批生图上限 (1–8)</span>
            <input className="insp-input tabular" type="number" min={1} max={8} value={policy.image_max_batch} onChange={(e) => update('image_max_batch', Number(e.target.value))} />
          </label>
          <label className="mc-field">
            <span>分叉重写温度</span>
            <input className="insp-input tabular" type="number" step="0.05" min={0} max={1.5} value={policy.fork_temperature} onChange={(e) => update('fork_temperature', Number(e.target.value))} />
          </label>
        </div>

        <strong style={{ fontSize: 12, marginTop: 4 }}>默认四维硬预算（4D Budget）</strong>
        <div className="mc-grid-2">
          <label className="mc-field">
            <span>Max Turns</span>
            <input className="insp-input tabular" type="number" min={1} max={128} value={policy.default_budget_max_turns} onChange={(e) => update('default_budget_max_turns', Number(e.target.value))} />
          </label>
          <label className="mc-field">
            <span>Max Tool Calls</span>
            <input className="insp-input tabular" type="number" min={1} max={256} value={policy.default_budget_max_tool_calls} onChange={(e) => update('default_budget_max_tool_calls', Number(e.target.value))} />
          </label>
          <label className="mc-field">
            <span>Max Tokens</span>
            <input className="insp-input tabular" type="number" step={10000} min={10000} value={policy.default_budget_max_tokens} onChange={(e) => update('default_budget_max_tokens', Number(e.target.value))} />
          </label>
          <label className="mc-field">
            <span>Max Cost (USD)</span>
            <input className="insp-input tabular" type="number" step="0.1" min={0.05} value={policy.default_budget_max_cost_usd} onChange={(e) => update('default_budget_max_cost_usd', Number(e.target.value))} />
          </label>
        </div>

        <strong style={{ fontSize: 12, marginTop: 4 }}>全自动跑到待签发（不跳过人工审批）</strong>
        <div className="mc-grid-2">
          <label className="mc-field">
            <span>自动修订复核轮数 (0–3)</span>
            <input className="insp-input tabular" type="number" min={0} max={3} value={policy.auto_revise_max_rounds} onChange={(e) => update('auto_revise_max_rounds', Number(e.target.value))} />
          </label>
          <label className="mc-field" style={{ justifyContent: 'center' }}>
            <span style={{ display: 'flex', alignItems: 'center', gap: 6, cursor: 'pointer' }}>
              <input
                type="checkbox"
                checked={policy.auto_generate_cover}
                onChange={(e) => update('auto_generate_cover', e.target.checked)}
              />
              成稿后自动生成封面
            </span>
          </label>
        </div>
      </div>

      <div className="mc-adv-box" style={{ gap: 10 }}>
        <strong style={{ fontSize: 12.5 }}>核心系统提示词与温度（热生效）</strong>
        {PROMPT_FIELDS.map((f) => (
          <div key={String(f.key)} style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <div className="insp-row-between" style={{ gap: 8 }}>
              <div>
                <strong style={{ fontSize: 12 }}>{f.label}</strong>
                <div className="insp-muted" style={{ fontSize: 10.5 }}>{f.hint}</div>
              </div>
              {f.tempKey && (
                <label style={{ display: 'flex', alignItems: 'center', gap: 4, fontSize: 11, whiteSpace: 'nowrap' }}>
                  Temp
                  <input
                    className="insp-input tabular"
                    style={{ width: 64, height: 26, fontSize: 11 }}
                    type="number"
                    step="0.05"
                    min={0}
                    max={1.5}
                    value={policy[f.tempKey] as number}
                    onChange={(e) => update(f.tempKey!, Number(e.target.value) as never)}
                  />
                </label>
              )}
            </div>
            <textarea
              className="insp-article"
              style={{ width: '100%', minHeight: 82, resize: 'vertical', fontFamily: 'inherit', fontSize: 11.5 }}
              value={policy[f.key] as string}
              onChange={(e) => update(f.key, e.target.value as never)}
            />
          </div>
        ))}
      </div>

      <div className="insp-row-between" style={{ paddingBottom: 8 }}>
        <button type="button" className="tool-btn" disabled={saving} onClick={() => void handleReset()}>
          <RefreshCw size={13} /> 恢复默认
        </button>
        <button type="button" className="btn-blue" disabled={saving} onClick={() => void handleSave()}>
          <Save size={13} /> {saving ? '保存中…' : '保存并热同步'}
        </button>
      </div>
    </div>
  );
}
