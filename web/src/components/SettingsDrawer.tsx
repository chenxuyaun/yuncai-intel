import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react';
import { PolicyPanel } from './PolicyPanel';
import { CheckCircle2, ChevronDown, ChevronRight, KeyRound, LayoutGrid, Plus, RefreshCw, ShieldCheck, SlidersHorizontal, Trash2, X, XCircle } from 'lucide-react';

type WireProtocol = 'openai-compatible' | 'anthropic' | 'gemini' | 'local-workflow';
type ModelPurpose = 'chat' | 'image' | 'video' | 'embedding';

interface ModelEntry {
  id: string;
  name: string;
  purpose: ModelPurpose;
  enabled: boolean;
  input_usd_per_1m?: number | null;
  cached_input_usd_per_1m?: number | null;
  output_usd_per_1m?: number | null;
}

interface RoleTarget {
  provider_id: string;
  model_id: string;
}

type RoleKey = 'extract' | 'draft' | 'verify' | 'assist' | 'image';

const ROLE_META: { key: RoleKey; label: string; desc: string; purpose: 'chat' | 'image' }[] = [
  { key: 'extract', label: '解构抽取', desc: 'intel-decomposer 结构化提取', purpose: 'chat' },
  { key: 'draft', label: '流式主笔', desc: 'intel-orchestrator 长文成稿', purpose: 'chat' },
  { key: 'verify', label: '矛盾核验', desc: 'intel-orchestrator 语义复核与去 AI 味', purpose: 'chat' },
  { key: 'assist', label: '助手派生', desc: 'intel-gateway 问答与改写', purpose: 'chat' },
  { key: 'image', label: '封面生图', desc: 'ImageGenPort 封面渲染', purpose: 'image' },
];

interface ProviderEntry {
  id: string;
  provider_key: string;
  display_name: string;
  protocol: WireProtocol;
  base_url: string;
  qps_limit?: number;
  timeout_secs?: number;
  has_key: boolean;
  key_hint?: string | null;
  is_default: boolean;
  is_default_image: boolean;
  models: ModelEntry[];
}

interface WeChatView {
  configured: boolean;
  key_hint?: string | null;
  extra_id_hint?: string | null;
  default_thumb_media_id?: string | null;
}

const PROTOCOL_LABELS: Record<WireProtocol, string> = {
  'openai-compatible': 'OpenAI 兼容',
  anthropic: 'Anthropic Messages',
  gemini: 'Google Gemini（兼容端点）',
  'local-workflow': '本机工作流（未接入适配器）',
};

const PURPOSE_LABELS: Record<ModelPurpose, string> = {
  chat: '对话与写作',
  image: '绘图',
  video: '视频',
  embedding: '向量嵌入',
};

const CATALOG: Omit<ProviderEntry, 'id' | 'has_key' | 'key_hint' | 'is_default' | 'is_default_image'>[] = [
  {
    provider_key: 'qwen',
    display_name: '通义千问 · DashScope',
    protocol: 'openai-compatible',
    base_url: 'https://dashscope.aliyuncs.com/compatible-mode/v1',
    models: [
      { id: 'qwen-plus', name: 'Qwen-Plus', purpose: 'chat', enabled: true },
      { id: 'qwen-flash', name: 'Qwen-Flash', purpose: 'chat', enabled: true },
    ],
  },
  {
    provider_key: 'openai',
    display_name: 'OpenAI',
    protocol: 'openai-compatible',
    base_url: 'https://api.openai.com/v1',
    models: [
      { id: 'gpt-4o', name: 'GPT-4o', purpose: 'chat', enabled: true },
      { id: 'gpt-4o-mini', name: 'GPT-4o Mini', purpose: 'chat', enabled: true },
    ],
  },
  {
    provider_key: 'anthropic',
    display_name: 'Anthropic Claude',
    protocol: 'anthropic',
    base_url: 'https://api.anthropic.com/v1',
    models: [{ id: 'claude-3-7-sonnet-latest', name: 'Claude 3.7 Sonnet', purpose: 'chat', enabled: true }],
  },
  {
    provider_key: 'gemini',
    display_name: 'Google Gemini',
    protocol: 'gemini',
    base_url: 'https://generativelanguage.googleapis.com/v1beta/openai',
    models: [
      { id: 'gemini-2.5-pro', name: 'Gemini 2.5 Pro', purpose: 'chat', enabled: true },
      { id: 'gemini-2.5-flash', name: 'Gemini 2.5 Flash', purpose: 'chat', enabled: true },
    ],
  },
  {
    provider_key: 'ollama',
    display_name: 'Ollama 本机模型',
    protocol: 'openai-compatible',
    base_url: 'http://127.0.0.1:11434/v1',
    models: [{ id: 'qwen2.5:14b', name: 'Qwen 2.5 14B', purpose: 'chat', enabled: true }],
  },
  {
    provider_key: 'comfyui',
    display_name: 'ComfyUI 本机工作流',
    protocol: 'local-workflow',
    base_url: 'http://127.0.0.1:8188',
    models: [
      { id: 'flux-dev', name: 'FLUX.1 Dev 场景绘图', purpose: 'image', enabled: true },
      { id: 'wan2.1-i2v', name: 'Wan2.1 图生视频', purpose: 'video', enabled: true },
    ],
  },
];

interface Props {
  onClose: () => void;
  onUpdated: () => void;
  onOpenSystemView?: () => void;
}

export function SettingsDrawer({ onClose, onUpdated, onOpenSystemView }: Props) {
  const [providers, setProviders] = useState<ProviderEntry[]>([]);
  const [roleBindings, setRoleBindings] = useState<Record<string, RoleTarget[]>>({});
  const [configVersion, setConfigVersion] = useState<number>(0);
  const [devMode, setDevMode] = useState(false);
  const [quickKeys, setQuickKeys] = useState<Record<string, string>>({});
  const [writingPrefs, setWritingPrefs] = useState<string[]>([]);
  const [newPrefInput, setNewPrefInput] = useState('');
  const [savingPrefs, setSavingPrefs] = useState(false);
  const [rolesOpen, setRolesOpen] = useState(false);
  const [savingRoles, setSavingRoles] = useState(false);
  const [wechat, setWechat] = useState<WeChatView | null>(null);
  const [drawerTab, setDrawerTab] = useState<'models' | 'policy'>('models');
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [addingMode, setAddingMode] = useState<'closed' | 'catalog' | 'custom'>('closed');
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [testingId, setTestingId] = useState<string | null>(null);
  const [savingId, setSavingId] = useState<string | null>(null);
  const [notes, setNotes] = useState<Record<string, { ok: boolean; text: string }>>({});

  // Expanded editor state
  const [keyInput, setKeyInput] = useState('');
  const [displayNameInput, setDisplayNameInput] = useState('');
  const [baseUrlInput, setBaseUrlInput] = useState('');
  const [protocolInput, setProtocolInput] = useState<WireProtocol>('openai-compatible');
  const [qpsInput, setQpsInput] = useState('4.5');
  const [timeoutInput, setTimeoutInput] = useState('120');
  const [newModelId, setNewModelId] = useState('');
  const [newModelName, setNewModelName] = useState('');
  const [newModelPurpose, setNewModelPurpose] = useState<ModelPurpose>('chat');
  const [editingPriceKey, setEditingPriceKey] = useState<string | null>(null);
  const [priceIn, setPriceIn] = useState('');
  const [priceCache, setPriceCache] = useState('');
  const [priceOut, setPriceOut] = useState('');

  // Custom add draft
  const [cName, setCName] = useState('');
  const [cProto, setCProto] = useState<WireProtocol>('openai-compatible');
  const [cUrl, setCUrl] = useState('');
  const [cKey, setCKey] = useState('');
  const [cModel, setCModel] = useState('');
  const [cPurpose, setCPurpose] = useState<ModelPurpose>('image');

  // WeChat draft
  const [wxOpen, setWxOpen] = useState(false);
  const [wxId, setWxId] = useState('');
  const [wxSec, setWxSec] = useState('');
  const [wxThumb, setWxThumb] = useState('');

  const syncEditor = (p: ProviderEntry) => {
    setKeyInput('');
    setDisplayNameInput(p.display_name);
    setBaseUrlInput(p.base_url);
    setProtocolInput(p.protocol);
    setQpsInput(String(p.qps_limit ?? 4.5));
    setTimeoutInput(String(p.timeout_secs ?? 120));
    setNewModelId('');
    setNewModelName('');
    setNewModelPurpose(p.provider_key === 'muse2api' ? 'image' : 'chat');
  };

  const load = useCallback(async () => {
    const res = await fetch('/api/v1/settings');
    if (res.ok) {
      const d = await res.json();
      const list: ProviderEntry[] = d.providers ?? [];
      setProviders(list);
      setRoleBindings(d.role_bindings ?? {});
      setConfigVersion(typeof d.config_version === 'number' ? d.config_version : 0);
      setWechat(d.wechat ?? null);
      setWxThumb(d.wechat?.default_thumb_media_id ?? '');
      const target = list.find((x) => x.id === expandedId) ?? list[0];
      if (target) syncEditor(target);
    }
    try {
      const pr = await fetch('/api/v1/settings/policy');
      if (pr.ok) {
        const pd = await pr.json();
        const prefs = pd.policy?.writing_preferences;
        if (Array.isArray(prefs)) setWritingPrefs(prefs.filter((x: unknown): x is string => typeof x === 'string'));
      }
    } catch {
      /* ignore */
    }
  }, [expandedId]);

  const saveWritingPreferences = async (nextPrefs: string[]) => {
    setSavingPrefs(true);
    try {
      const res = await fetch('/api/v1/settings/policy', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ patch: { writing_preferences: nextPrefs } }),
      });
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      const saved = d.policy?.writing_preferences;
      if (Array.isArray(saved)) setWritingPrefs(saved);
      setNotes((prev) => ({
        ...prev,
        prefs: { ok: true, text: '已保存写作习惯，后续写稿和配图会自动生效' },
      }));
      onUpdated();
    } catch (e) {
      setNotes((prev) => ({
        ...prev,
        prefs: { ok: false, text: e instanceof Error ? e.message : '保存习惯失败' },
      }));
    } finally {
      setSavingPrefs(false);
    }
  };

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const dormantTemplates = useMemo(() => {
    const existing = new Set(providers.map((p) => p.provider_key));
    return CATALOG.filter((t) => !existing.has(t.provider_key));
  }, [providers]);

  const openEditor = (p: ProviderEntry) => {
    if (expandedId === p.id) {
      setExpandedId(null);
      return;
    }
    setExpandedId(p.id);
    setAddingMode('closed');
    setShowAdvanced(true);
    syncEditor(p);
  };

  const saveProvider = async (provider: ProviderEntry, opts?: { apiKey?: string; clearKey?: boolean }) => {
    setSavingId(provider.id);
    try {
      const res = await fetch('/api/v1/settings/providers', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          provider,
          api_key: opts?.apiKey?.trim() || undefined,
          clear_key: opts?.clearKey,
        }),
      });
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      setProviders(d.providers);
      if (d.settings?.role_bindings) setRoleBindings(d.settings.role_bindings);
      if (typeof d.config_version === 'number') setConfigVersion(d.config_version);
      setKeyInput('');
      setNotes((prev) => ({ ...prev, [provider.id]: { ok: true, text: d.message } }));
      onUpdated();
    } catch (e) {
      setNotes((prev) => ({ ...prev, [provider.id]: { ok: false, text: e instanceof Error ? e.message : '保存失败' } }));
    } finally {
      setSavingId(null);
    }
  };

  const handleSaveExpanded = async (e: FormEvent, p: ProviderEntry) => {
    e.preventDefault();
    await saveProvider(
      {
        ...p,
        display_name: displayNameInput.trim() || p.display_name,
        base_url: baseUrlInput.trim().replace(/\/+$/, '') || p.base_url,
        protocol: protocolInput,
        qps_limit: Number(qpsInput) > 0 ? Number(qpsInput) : (p.qps_limit ?? 4.5),
        timeout_secs: Number(timeoutInput) >= 10 ? Math.round(Number(timeoutInput)) : (p.timeout_secs ?? 120),
      },
      { apiKey: keyInput }
    );
  };

  const handleDelete = async (id: string) => {
    const res = await fetch('/api/v1/settings/providers', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id }),
    });
    if (res.ok) {
      const d = await res.json();
      setProviders(d.providers);
      if (d.settings?.role_bindings) setRoleBindings(d.settings.role_bindings);
      if (typeof d.config_version === 'number') setConfigVersion(d.config_version);
      if (expandedId === id) setExpandedId(null);
      setConfirmDeleteId(null);
      onUpdated();
    }
  };

  const handleProbe = async (p: ProviderEntry) => {
    setTestingId(p.id);
    try {
      const res = await fetch('/api/v1/settings/providers/probe', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          id: p.id,
          base_url: expandedId === p.id ? baseUrlInput : p.base_url,
          protocol: expandedId === p.id ? protocolInput : p.protocol,
          api_key: expandedId === p.id && keyInput.trim() ? keyInput.trim() : undefined,
        }),
      });
      const d = await res.json();
      setNotes((prev) => ({ ...prev, [p.id]: { ok: Boolean(d.ok), text: d.message || '检测完成' } }));
      if (d.ok && Array.isArray(d.models) && d.models.length > 0) {
        const existing = new Set(p.models.map((m) => m.id));
        const appended: ModelEntry[] = d.models
          .filter((mid: string) => !existing.has(mid))
          .slice(0, 10)
          .map((mid: string) => ({
            id: mid,
            name: mid,
            purpose: p.is_default_image || p.provider_key === 'muse2api' ? 'image' : 'chat',
            enabled: true,
          }));
        if (appended.length > 0) {
          await saveProvider({ ...p, models: [...p.models, ...appended] });
        }
      }
    } catch (e) {
      setNotes((prev) => ({ ...prev, [p.id]: { ok: false, text: e instanceof Error ? e.message : '探测失败' } }));
    } finally {
      setTestingId(null);
    }
  };

  const handleAddFromCatalog = async (tplKey: string) => {
    const tpl = CATALOG.find((t) => t.provider_key === tplKey);
    if (!tpl) return;
    const created: ProviderEntry = {
      ...tpl,
      id: `prov-${tpl.provider_key}-${Date.now().toString(36)}`,
      has_key: false,
      is_default: false,
      is_default_image: false,
    };
    await saveProvider(created);
    setAddingMode('closed');
    setExpandedId(created.id);
    syncEditor(created);
  };

  const handleCreateCustom = async (e: FormEvent) => {
    e.preventDefault();
    if (!cName.trim() || !cUrl.trim()) return;
    const created: ProviderEntry = {
      id: `prov-custom-${Date.now().toString(36)}`,
      provider_key: 'custom',
      display_name: cName.trim(),
      protocol: cProto,
      base_url: cUrl.trim().replace(/\/+$/, ''),
      has_key: Boolean(cKey.trim()),
      is_default: false,
      is_default_image: cPurpose === 'image',
      models: cModel.trim()
        ? [{ id: cModel.trim(), name: cModel.trim(), purpose: cPurpose, enabled: true }]
        : [],
    };
    await saveProvider(created, { apiKey: cKey });
    setCName('');
    setCUrl('');
    setCKey('');
    setCModel('');
    setAddingMode('closed');
    setExpandedId(created.id);
    syncEditor(created);
  };

  const handleSaveWechat = async () => {
    setSavingId('wechat');
    try {
      const res = await fetch('/api/v1/settings', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          group: 'wechat',
          app_id: wxId || undefined,
          app_secret: wxSec || undefined,
          default_thumb_media_id: wxThumb,
        }),
      });
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      setWechat(d.settings?.wechat ?? null);
      setWxId('');
      setWxSec('');
      setNotes((prev) => ({ ...prev, wechat: { ok: true, text: d.message } }));
    } catch (e) {
      setNotes((prev) => ({ ...prev, wechat: { ok: false, text: e instanceof Error ? e.message : '保存失败' } }));
    } finally {
      setSavingId(null);
    }
  };

  const openPriceEditor = (providerId: string, m: ModelEntry) => {
    const key = `${providerId}::${m.id}`;
    if (editingPriceKey === key) {
      setEditingPriceKey(null);
      return;
    }
    setEditingPriceKey(key);
    setPriceIn(m.input_usd_per_1m != null ? String(m.input_usd_per_1m) : '');
    setPriceCache(m.cached_input_usd_per_1m != null ? String(m.cached_input_usd_per_1m) : '');
    setPriceOut(m.output_usd_per_1m != null ? String(m.output_usd_per_1m) : '');
  };

  const parseOptionalPrice = (raw: string): number | null | 'invalid' => {
    const t = raw.trim();
    if (!t) return null;
    const n = Number(t);
    if (!Number.isFinite(n) || n < 0) return 'invalid';
    return n;
  };

  const handleSaveModelPrice = async (p: ProviderEntry, m: ModelEntry, clear = false) => {
    if (clear) {
      const next = p.models.map((x) =>
        x.id === m.id
          ? { ...x, input_usd_per_1m: null, cached_input_usd_per_1m: null, output_usd_per_1m: null }
          : x
      );
      await saveProvider({ ...p, models: next });
      setEditingPriceKey(null);
      return;
    }
    const inp = parseOptionalPrice(priceIn);
    const cache = parseOptionalPrice(priceCache);
    const out = parseOptionalPrice(priceOut);
    if (inp === 'invalid' || cache === 'invalid' || out === 'invalid') {
      setNotes((prev) => ({ ...prev, [p.id]: { ok: false, text: '单价必须为 ≥ 0 的数字（留空表示未定价）' } }));
      return;
    }
    const next = p.models.map((x) =>
      x.id === m.id
        ? { ...x, input_usd_per_1m: inp, cached_input_usd_per_1m: cache, output_usd_per_1m: out }
        : x
    );
    await saveProvider({ ...p, models: next });
    setEditingPriceKey(null);
  };

  const handleTestWechat = async () => {
    setTestingId('wechat');
    try {
      const res = await fetch('/api/v1/settings/test', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target: 'wechat' }),
      });
      const d = await res.json();
      setNotes((prev) => ({ ...prev, wechat: { ok: Boolean(d.ok), text: d.message } }));
    } finally {
      setTestingId(null);
    }
  };

  const modelChoicesFor = (purpose: 'chat' | 'image') =>
    providers.flatMap((p) =>
      p.models
        .filter((m) => m.enabled && m.purpose === purpose)
        .map((m) => ({
          value: `${p.id}::${m.id}`,
          label: `${p.display_name} / ${m.id}`,
          target: { provider_id: p.id, model_id: m.id } as RoleTarget,
        }))
    );

  const encodeTarget = (t?: RoleTarget) => (t ? `${t.provider_id}::${t.model_id}` : '');
  const decodeTarget = (v: string): RoleTarget | null => {
    if (!v) return null;
    const idx = v.indexOf('::');
    if (idx <= 0) return null;
    return { provider_id: v.slice(0, idx), model_id: v.slice(idx + 2) };
  };

  const updateRoleSlot = (role: RoleKey, slot: 0 | 1, rawValue: string) => {
    setRoleBindings((prev) => {
      const cur = [...(prev[role] ?? [])];
      const decoded = decodeTarget(rawValue);
      if (slot === 0) {
        const next: RoleTarget[] = [];
        if (decoded) next.push(decoded);
        if (cur[1] && (!decoded || cur[1].provider_id !== decoded.provider_id || cur[1].model_id !== decoded.model_id)) {
          next.push(cur[1]);
        }
        return { ...prev, [role]: next };
      }
      const next: RoleTarget[] = cur[0] ? [cur[0]] : [];
      if (decoded && (!cur[0] || cur[0].provider_id !== decoded.provider_id || cur[0].model_id !== decoded.model_id)) {
        next.push(decoded);
      }
      return { ...prev, [role]: next };
    });
  };

  const handleSaveRoles = async () => {
    setSavingRoles(true);
    try {
      const res = await fetch('/api/v1/settings/roles', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ role_bindings: roleBindings }),
      });
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      setRoleBindings(d.role_bindings ?? {});
      if (typeof d.config_version === 'number') setConfigVersion(d.config_version);
      setNotes((prev) => ({
        ...prev,
        roles: { ok: true, text: `已保存角色路由（v${d.config_version}），已通过 NATS 广播 4 服务热同步` },
      }));
      onUpdated();
    } catch (e) {
      setNotes((prev) => ({ ...prev, roles: { ok: false, text: e instanceof Error ? e.message : '保存角色路由失败' } }));
    } finally {
      setSavingRoles(false);
    }
  };

  const primaryChatProvider = useMemo(
    () =>
      providers.find((p) => p.is_default) ??
      providers.find((p) => p.models.some((m) => m.purpose === 'chat')) ??
      null,
    [providers]
  );

  const primaryImageProvider = useMemo(
    () =>
      providers.find((p) => p.is_default_image) ??
      providers.find((p) => p.models.some((m) => m.purpose === 'image') && p.protocol !== 'local-workflow') ??
      null,
    [providers]
  );

  const handleQuickSaveKey = async (p: ProviderEntry) => {
    const val = (quickKeys[p.id] ?? '').trim();
    if (!val) return;
    await saveProvider(p, { apiKey: val });
    setQuickKeys((prev) => ({ ...prev, [p.id]: '' }));
  };

  return (
    <div className="modal-backdrop right" onClick={onClose}>
      <aside className="asst-drawer mc-drawer" onClick={(e) => e.stopPropagation()} aria-label="偏好与连接设置">
        <div className="diff-head">
          <div style={{ display: 'flex', alignItems: 'center', gap: 9 }}>
            <KeyRound size={18} color="#2563EB" />
            <div>
              <h2>{devMode ? '模型中心 & 高级设置' : '设置'}</h2>
              <span>
                {devMode
                  ? '多供应商路由 · 提示词策略 · 系统视图'
                  : '配好主力写作模型即可开始，生图与微信直推均为可选项'}
              </span>
            </div>
          </div>
          <div style={{ display: 'flex', gap: 6 }}>
            {devMode && (
              <button
                type="button"
                className="btn-blue"
                style={{ height: 30, padding: '0 10px', fontSize: 12 }}
                onClick={() => {
                  setExpandedId(null);
                  setAddingMode((m) => (m === 'closed' ? 'catalog' : 'closed'));
                }}
              >
                <Plus size={14} /> {addingMode === 'closed' ? '添加供应商' : '收起'}
              </button>
            )}
            <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭设置">
              <X size={18} />
            </button>
          </div>
        </div>

        {!devMode ? (
          <div className="mc-scroll">
            {/* Calm 3-card everyday setup */}
            <div className="mc-row">
              <div className="mc-row-head">
                <div className="mc-row-info">
                  <div className="mc-title-line">
                    <span className={`rf-status-dot status-${primaryChatProvider?.has_key ? 'done' : 'idle'}`} />
                    <strong>1. 写作大模型（必填）</strong>
                    <span className={primaryChatProvider?.has_key ? 'rf-status-pill status-done' : 'insp-pill-gray'}>
                      {primaryChatProvider?.has_key ? '已就绪' : '待填写'}
                    </span>
                  </div>
                  <div className="mc-sub-line">
                    <span>
                      {primaryChatProvider
                        ? `当前通道：${primaryChatProvider.display_name}${primaryChatProvider.key_hint ? `（${primaryChatProvider.key_hint}）` : ''}`
                        : '尚未添加写作模型通道'}
                    </span>
                  </div>
                </div>
                {primaryChatProvider && (
                  <div className="mc-row-actions">
                    <button
                      type="button"
                      className="tool-btn mc-sm cw-press"
                      disabled={testingId === primaryChatProvider.id}
                      onClick={() => void handleProbe(primaryChatProvider)}
                    >
                      {testingId === primaryChatProvider.id ? '检测中…' : '测试连通'}
                    </button>
                  </div>
                )}
              </div>
              {primaryChatProvider && notes[primaryChatProvider.id] && (
                <div
                  className={`insp-invariant-box ${notes[primaryChatProvider.id].ok ? 'ok' : ''}`}
                  style={{ padding: '6px 9px', fontSize: 11.5 }}
                >
                  {notes[primaryChatProvider.id].ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                  <span>{notes[primaryChatProvider.id].text}</span>
                </div>
              )}
              {primaryChatProvider && (
                <div style={{ display: 'flex', gap: 8, marginTop: 8 }}>
                  <input
                    className="insp-input"
                    type="password"
                    autoComplete="new-password"
                    placeholder={
                      primaryChatProvider.has_key
                        ? `已保存 ${primaryChatProvider.key_hint}，如需更换可重新粘贴`
                        : '粘贴 API Key（如 sk-...，只存本机不上传）'
                    }
                    value={quickKeys[primaryChatProvider.id] ?? ''}
                    onChange={(e) =>
                      setQuickKeys((prev) => ({ ...prev, [primaryChatProvider.id]: e.target.value }))
                    }
                  />
                  <button
                    type="button"
                    className="btn-blue mc-sm cw-press"
                    disabled={savingId === primaryChatProvider.id || !(quickKeys[primaryChatProvider.id] ?? '').trim()}
                    onClick={() => void handleQuickSaveKey(primaryChatProvider)}
                  >
                    保存
                  </button>
                </div>
              )}
            </div>

            <div className="mc-row">
              <div className="mc-row-head">
                <div className="mc-row-info">
                  <div className="mc-title-line">
                    <span className={`rf-status-dot status-${primaryImageProvider?.has_key ? 'done' : 'idle'}`} />
                    <strong>2. 自动配图服务（可选）</strong>
                    <span className={primaryImageProvider?.has_key ? 'rf-status-pill status-done' : 'insp-pill-gray'}>
                      {primaryImageProvider?.has_key ? '已就绪' : '可先跳过'}
                    </span>
                  </div>
                  <div className="mc-sub-line">
                    <span>
                      {primaryImageProvider
                        ? `当前通道：${primaryImageProvider.display_name}（不配也能正常写文章）`
                        : '不配也能正常写文章，需要自动生成封面或小红书套图时再配'}
                    </span>
                  </div>
                </div>
                {primaryImageProvider && (
                  <div className="mc-row-actions">
                    <button
                      type="button"
                      className="tool-btn mc-sm cw-press"
                      disabled={testingId === primaryImageProvider.id}
                      onClick={() => void handleProbe(primaryImageProvider)}
                    >
                      {testingId === primaryImageProvider.id ? '检测中…' : '测试连通'}
                    </button>
                  </div>
                )}
              </div>
              {primaryImageProvider && notes[primaryImageProvider.id] && (
                <div
                  className={`insp-invariant-box ${notes[primaryImageProvider.id].ok ? 'ok' : ''}`}
                  style={{ padding: '6px 9px', fontSize: 11.5 }}
                >
                  {notes[primaryImageProvider.id].ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                  <span>{notes[primaryImageProvider.id].text}</span>
                </div>
              )}
              {primaryImageProvider && (
                <div style={{ display: 'flex', gap: 8, marginTop: 8 }}>
                  <input
                    className="insp-input"
                    type="password"
                    autoComplete="new-password"
                    placeholder={
                      primaryImageProvider.has_key
                        ? `已保存 ${primaryImageProvider.key_hint}，如需更换可重新粘贴`
                        : '粘贴生图接口 API Key（可选）'
                    }
                    value={quickKeys[primaryImageProvider.id] ?? ''}
                    onChange={(e) =>
                      setQuickKeys((prev) => ({ ...prev, [primaryImageProvider.id]: e.target.value }))
                    }
                  />
                  <button
                    type="button"
                    className="btn-blue mc-sm cw-press"
                    disabled={savingId === primaryImageProvider.id || !(quickKeys[primaryImageProvider.id] ?? '').trim()}
                    onClick={() => void handleQuickSaveKey(primaryImageProvider)}
                  >
                    保存
                  </button>
                </div>
              )}
            </div>

            <div className={`mc-row ${wxOpen ? 'open' : ''}`}>
              <div className="mc-row-head">
                <div className="mc-row-info">
                  <div className="mc-title-line">
                    <span className={`rf-status-dot status-${wechat?.configured ? 'done' : 'idle'}`} />
                    <strong>3. 公众号草稿箱直推（可选）</strong>
                    <span className="rf-status-pill status-done">绝不自动群发</span>
                  </div>
                  <div className="mc-sub-line">
                    <span>
                      不配也能直接点「复制公众号排版」粘贴发文
                      {wechat?.extra_id_hint ? ` · 已配 AppID ${wechat.extra_id_hint}` : ''}
                    </span>
                  </div>
                </div>
                <div className="mc-row-actions">
                  {wechat?.configured && (
                    <button
                      type="button"
                      className="tool-btn mc-sm cw-press"
                      disabled={testingId === 'wechat'}
                      onClick={() => void handleTestWechat()}
                    >
                      {testingId === 'wechat' ? '检测中…' : '测试连通'}
                    </button>
                  )}
                  <button
                    type="button"
                    className={wxOpen ? 'btn-blue mc-sm cw-press' : 'tool-btn mc-sm cw-press'}
                    onClick={() => setWxOpen((v) => !v)}
                  >
                    {wxOpen ? '收起' : '配置'}
                  </button>
                </div>
              </div>
              {notes.wechat && (
                <div
                  className={`insp-invariant-box ${notes.wechat.ok ? 'ok' : ''}`}
                  style={{ padding: '6px 9px', fontSize: 11.5 }}
                >
                  {notes.wechat.ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                  <span>{notes.wechat.text}</span>
                </div>
              )}
              {wxOpen && (
                <div className="mc-editor">
                  <div className="mc-grid-2">
                    <label className="mc-field">
                      <span>公众号 AppID</span>
                      <input
                        className="insp-input"
                        placeholder={wechat?.extra_id_hint ? `已存 ${wechat.extra_id_hint}` : 'wx...'}
                        value={wxId}
                        onChange={(e) => setWxId(e.target.value)}
                      />
                    </label>
                    <label className="mc-field">
                      <span>AppSecret（只写不回显）</span>
                      <input
                        className="insp-input"
                        type="password"
                        autoComplete="new-password"
                        placeholder={wechat?.key_hint ? `已存 ${wechat.key_hint}` : '粘贴 Secret'}
                        value={wxSec}
                        onChange={(e) => setWxSec(e.target.value)}
                      />
                    </label>
                  </div>
                  <div className="insp-row-between" style={{ justifyContent: 'flex-end', gap: 8 }}>
                    <button
                      type="button"
                      className="btn-blue cw-press"
                      disabled={savingId === 'wechat'}
                      onClick={() => void handleSaveWechat()}
                    >
                      保存微信配置
                    </button>
                  </div>
                </div>
              )}
            </div>

            <div className="mc-row">
              <div className="mc-row-head">
                <div className="mc-row-info">
                  <div className="mc-title-line">
                    <span className={`rf-status-dot status-${writingPrefs.length > 0 ? 'done' : 'idle'}`} />
                    <strong>4. 我的写作习惯（可选）</strong>
                    <span className="insp-pill-gray tabular">{writingPrefs.length} 条</span>
                  </div>
                  <div className="mc-sub-line">
                    <span>不用懂提示词，用大白话写下偏好（也可以直接在对话里说「记住以后…」）</span>
                  </div>
                </div>
              </div>
              {notes.prefs && (
                <div
                  className={`insp-invariant-box ${notes.prefs.ok ? 'ok' : ''}`}
                  style={{ padding: '6px 9px', fontSize: 11.5 }}
                >
                  {notes.prefs.ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                  <span>{notes.prefs.text}</span>
                </div>
              )}
              {writingPrefs.length > 0 && (
                <div className="cw-pref-chips">
                  {writingPrefs.map((pref) => (
                    <span key={pref} className="cw-pref-chip">
                      {pref}
                      <button
                        type="button"
                        aria-label={`删除习惯：${pref}`}
                        disabled={savingPrefs}
                        onClick={() => void saveWritingPreferences(writingPrefs.filter((p) => p !== pref))}
                      >
                        ×
                      </button>
                    </span>
                  ))}
                </div>
              )}
              <div style={{ display: 'flex', gap: 8, marginTop: 8 }}>
                <input
                  className="insp-input"
                  placeholder="例：禁用「综上所述」/ 风格克制客观 / 配图用浅木极简风"
                  value={newPrefInput}
                  onChange={(e) => setNewPrefInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && newPrefInput.trim()) {
                      e.preventDefault();
                      const val = newPrefInput.trim();
                      setNewPrefInput('');
                      void saveWritingPreferences([...writingPrefs, val]);
                    }
                  }}
                />
                <button
                  type="button"
                  className="btn-blue mc-sm cw-press"
                  disabled={savingPrefs || !newPrefInput.trim()}
                  onClick={() => {
                    const val = newPrefInput.trim();
                    if (!val) return;
                    setNewPrefInput('');
                    void saveWritingPreferences([...writingPrefs, val]);
                  }}
                >
                  记住
                </button>
              </div>
            </div>

            <div className="mc-row" style={{ background: '#FAF9F6' }}>
              <div className="mc-row-head">
                <div className="mc-row-info">
                  <div className="mc-title-line">
                    <SlidersHorizontal size={14} color="#475569" />
                    <strong>高级与开发者选项</strong>
                  </div>
                  <div className="mc-sub-line">
                    <span>多厂商接入、角色路由、提示词策略、单价设置与内部系统运行图</span>
                  </div>
                </div>
                <div className="mc-row-actions">
                  <button
                    type="button"
                    className="tool-btn mc-sm cw-press"
                    onClick={() => setDevMode(true)}
                  >
                    <ChevronRight size={13} /> 展开高级设置
                  </button>
                </div>
              </div>
              {onOpenSystemView && (
                <div style={{ marginTop: 8, paddingTop: 8, borderTop: '1px solid rgba(17,19,24,0.06)', display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <span style={{ fontSize: 12, color: '#64748B' }}>需要排查服务状态、链路或边界？</span>
                  <button type="button" className="tool-btn mc-sm cw-press" onClick={onOpenSystemView}>
                    <LayoutGrid size={13} /> 打开系统视图
                  </button>
                </div>
              )}
            </div>
          </div>
        ) : (
          <>
        <div className="insp-invariant-box" style={{ fontSize: 11.5, justifyContent: 'space-between' }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 7 }}>
            <ShieldCheck size={15} />
            <span>
              目录存 <code>.secrets/providers.json</code>（v{configVersion} · NATS 热同步），密钥仅写 <code>.env</code>，永不回传明文 Key。
            </span>
          </div>
          <button type="button" className="tool-btn mc-sm" onClick={() => setDevMode(false)}>
            <ChevronDown size={12} /> 返回简洁设置
          </button>
        </div>

        <div style={{ display: 'flex', gap: 6, alignItems: 'center', justifyContent: 'space-between' }}>
          <div style={{ display: 'flex', gap: 6 }}>
            <button
              type="button"
              className={`tool-btn ${drawerTab === 'models' ? 'active' : ''}`}
              onClick={() => setDrawerTab('models')}
            >
              模型与凭据
            </button>
            <button
              type="button"
              className={`tool-btn ${drawerTab === 'policy' ? 'active' : ''}`}
              onClick={() => setDrawerTab('policy')}
            >
              策略与提示词
            </button>
          </div>
          {onOpenSystemView && (
            <button type="button" className="tool-btn mc-sm" onClick={onOpenSystemView}>
              <LayoutGrid size={13} /> 系统视图
            </button>
          )}
        </div>

        <div className="mc-scroll">
          {drawerTab === 'policy' ? (
            <PolicyPanel onUpdated={onUpdated} />
          ) : (
            <>
          {/* Role Routing Section (P2) */}
          <div className={`mc-row ${rolesOpen ? 'open' : ''}`}>
            <div className="mc-row-head">
              <div className="mc-row-info">
                <div className="mc-title-line">
                  <span className="rf-status-dot status-done" />
                  <strong>能力角色路由</strong>
                  <span className="insp-pill-gray tabular">v{configVersion}</span>
                  <span className="insp-muted">5 角色 · 主备 Fallback</span>
                </div>
                <div className="mc-sub-line">
                  <span>
                    解构 {roleBindings.extract?.[0]?.model_id ?? '—'} · 主笔 {roleBindings.draft?.[0]?.model_id ?? '—'} · 生图 {roleBindings.image?.[0]?.model_id ?? '—'}
                  </span>
                </div>
              </div>
              <div className="mc-row-actions">
                <button type="button" className={rolesOpen ? 'btn-blue mc-sm' : 'tool-btn mc-sm'} onClick={() => setRolesOpen((v) => !v)}>
                  {rolesOpen ? '收起' : '配置路由'}
                </button>
              </div>
            </div>
            {notes.roles && (
              <div className={`insp-invariant-box ${notes.roles.ok ? 'ok' : ''}`} style={{ padding: '6px 9px', fontSize: 11.5 }}>
                {notes.roles.ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                <span>{notes.roles.text}</span>
              </div>
            )}
            {rolesOpen && (
              <div className="mc-editor">
                <div className="mc-role-list">
                  {ROLE_META.map((role) => {
                    const choices = modelChoicesFor(role.purpose);
                    const chain = roleBindings[role.key] ?? [];
                    return (
                      <div key={role.key} className="mc-role-row">
                        <div className="mc-role-meta">
                          <strong>{role.label}</strong>
                          <span>{role.desc}</span>
                        </div>
                        <div className="mc-role-selects">
                          <label className="mc-field">
                            <span>主模型</span>
                            <select
                              className="insp-input"
                              value={encodeTarget(chain[0])}
                              onChange={(e) => updateRoleSlot(role.key, 0, e.target.value)}
                            >
                              <option value="">（未指定）</option>
                              {choices.map((c) => (
                                <option key={c.value} value={c.value}>{c.label}</option>
                              ))}
                            </select>
                          </label>
                          <label className="mc-field">
                            <span>备选 Fallback</span>
                            <select
                              className="insp-input"
                              value={encodeTarget(chain[1])}
                              onChange={(e) => updateRoleSlot(role.key, 1, e.target.value)}
                            >
                              <option value="">（无备选）</option>
                              {choices.map((c) => (
                                <option key={c.value} value={c.value}>{c.label}</option>
                              ))}
                            </select>
                          </label>
                        </div>
                      </div>
                    );
                  })}
                </div>
                <div className="insp-row-between" style={{ justifyContent: 'flex-end', gap: 8 }}>
                  <button type="button" className="tool-btn" onClick={() => setRolesOpen(false)}>收起</button>
                  <button type="button" className="btn-blue" disabled={savingRoles} onClick={() => void handleSaveRoles()}>
                    {savingRoles ? '同步中…' : '保存并热同步'}
                  </button>
                </div>
              </div>
            )}
          </div>
          {/* Add Provider Catalog / Custom */}
          {addingMode !== 'closed' && (
            <div className="mc-add-card">
              <div className="lens-switch" style={{ width: 'fit-content' }}>
                <button type="button" className={`lens-btn ${addingMode === 'catalog' ? 'active' : ''}`} onClick={() => setAddingMode('catalog')}>
                  内置主流供应商
                </button>
                <button type="button" className={`lens-btn ${addingMode === 'custom' ? 'active' : ''}`} onClick={() => setAddingMode('custom')}>
                  自定义兼容端点
                </button>
              </div>
              {addingMode === 'catalog' ? (
                dormantTemplates.length === 0 ? (
                  <p className="insp-empty">内置主流供应商均已添加，可切换「自定义兼容端点」添加任意聚合网关。</p>
                ) : (
                  <div className="mc-catalog-grid">
                    {dormantTemplates.map((tpl) => (
                      <button key={tpl.provider_key} type="button" className="mc-catalog-btn" onClick={() => void handleAddFromCatalog(tpl.provider_key)}>
                        <strong>{tpl.display_name}</strong>
                        <span>{PROTOCOL_LABELS[tpl.protocol]} · {tpl.models.length} 模型</span>
                      </button>
                    ))}
                  </div>
                )
              ) : (
                <form className="mc-form" autoComplete="off" onSubmit={(e) => void handleCreateCustom(e)}>
                  <div className="mc-grid-2">
                    <label className="mc-field">
                      <span>供应商名称 *</span>
                      <input className="insp-input" required placeholder="例：One API / 自建 Muse2API" value={cName} onChange={(e) => setCName(e.target.value)} />
                    </label>
                    <label className="mc-field">
                      <span>兼容协议</span>
                      <select className="insp-input" value={cProto} onChange={(e) => setCProto(e.target.value as WireProtocol)}>
                        {Object.entries(PROTOCOL_LABELS).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
                      </select>
                    </label>
                  </div>
                  <label className="mc-field">
                    <span>Base URL *</span>
                    <input className="insp-input" required placeholder="https://api.example.com/v1" value={cUrl} onChange={(e) => setCUrl(e.target.value)} />
                  </label>
                  <div className="mc-grid-2">
                    <label className="mc-field">
                      <span>首个模型 ID</span>
                      <input className="insp-input" placeholder="例：muse-image" value={cModel} onChange={(e) => setCModel(e.target.value)} />
                    </label>
                    <label className="mc-field">
                      <span>默认用途</span>
                      <select className="insp-input" value={cPurpose} onChange={(e) => setCPurpose(e.target.value as ModelPurpose)}>
                        {Object.entries(PURPOSE_LABELS).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
                      </select>
                    </label>
                  </div>
                  <label className="mc-field">
                    <span>API Key（只写不回显）</span>
                    <input className="insp-input" type="password" autoComplete="new-password" placeholder="sk-..." value={cKey} onChange={(e) => setCKey(e.target.value)} />
                  </label>
                  <div className="insp-row-between" style={{ justifyContent: 'flex-end', gap: 8 }}>
                    <button type="button" className="tool-btn" onClick={() => setAddingMode('closed')}>取消</button>
                    <button type="submit" className="btn-blue">创建并保存</button>
                  </div>
                </form>
              )}
            </div>
          )}

          {/* Provider Rows */}
          {providers.map((p) => {
            const isOpen = expandedId === p.id;
            const enabledCnt = p.models.filter((m) => m.enabled).length;
            const note = notes[p.id];
            return (
              <div key={p.id} className={`mc-row ${isOpen ? 'open' : ''}`}>
                <div className="mc-row-head">
                  <div className="mc-row-info">
                    <div className="mc-title-line">
                      <span className={`rf-status-dot status-${p.has_key ? 'done' : 'idle'}`} />
                      <strong>{p.display_name}</strong>
                      {p.is_default && <span className="insp-ref-pill">默认对话</span>}
                      {p.is_default_image && <span className="rf-status-pill status-done">默认生图</span>}
                      <span className="insp-pill-gray">{PROTOCOL_LABELS[p.protocol]}</span>
                      <span className="insp-muted tabular">{enabledCnt}/{p.models.length} 模型</span>
                    </div>
                    <div className="mc-sub-line">
                      <code>{p.base_url}</code>
                      {p.key_hint && <span>· {p.key_hint}</span>}
                    </div>
                  </div>
                  <div className="mc-row-actions">
                    <button type="button" className="tool-btn mc-sm" disabled={testingId === p.id} onClick={() => void handleProbe(p)}>
                      {testingId === p.id ? '检测中…' : '检测'}
                    </button>
                    {!p.is_default && p.models.some((m) => m.purpose === 'chat') && (
                      <button type="button" className="tool-btn mc-sm" onClick={() => void saveProvider({ ...p, is_default: true })}>
                        设为默认
                      </button>
                    )}
                    {!p.is_default_image && p.models.some((m) => m.purpose === 'image') && (
                      <button type="button" className="tool-btn mc-sm" onClick={() => void saveProvider({ ...p, is_default_image: true })}>
                        设为默认图
                      </button>
                    )}
                    <button type="button" className={isOpen ? 'btn-blue mc-sm' : 'tool-btn mc-sm'} onClick={() => openEditor(p)}>
                      {isOpen ? '收起' : '配置'}
                    </button>
                    {confirmDeleteId === p.id ? (
                      <>
                        <button type="button" className="btn-danger-outline mc-sm" onClick={() => void handleDelete(p.id)}>确认删</button>
                        <button type="button" className="tool-btn mc-sm" onClick={() => setConfirmDeleteId(null)}>取消</button>
                      </>
                    ) : (
                      <button type="button" className="icon-btn" style={{ width: 28, height: 28 }} title="删除供应商" onClick={() => setConfirmDeleteId(p.id)}>
                        <Trash2 size={13} />
                      </button>
                    )}
                  </div>
                </div>

                {note && (
                  <div className={`insp-invariant-box ${note.ok ? 'ok' : ''}`} style={{ padding: '6px 9px', fontSize: 11.5 }}>
                    {note.ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                    <span>{note.text}</span>
                  </div>
                )}

                {isOpen && (
                  <form className="mc-editor" onSubmit={(e) => void handleSaveExpanded(e, p)}>
                    <div className="mc-key-row">
                      <label className="mc-field" style={{ flex: 1 }}>
                        <span>API Key（只写不回显明文）</span>
                        <input
                          className="insp-input"
                          type="password"
                          autoComplete="new-password"
                          placeholder={p.has_key ? `已存 ${p.key_hint}，留空不修改` : '粘贴 API Key，如 sk-...'}
                          value={keyInput}
                          onChange={(e) => setKeyInput(e.target.value)}
                        />
                      </label>
                      {p.has_key && p.protocol !== 'local-workflow' && (
                        <button
                          type="button"
                          className="btn-danger-outline"
                          style={{ alignSelf: 'flex-end' }}
                          onClick={() => void saveProvider(p, { clearKey: true })}
                        >
                          清除密钥
                        </button>
                      )}
                    </div>

                    <button type="button" className="mc-adv-toggle" onClick={() => setShowAdvanced((v) => !v)}>
                      {showAdvanced ? '▾ 收起自定义设置与模型目录' : '▸ 展开自定义设置与模型目录（Base URL / 模型增删）'}
                    </button>

                    {showAdvanced && (
                      <div className="mc-adv-box">
                        <div className="mc-grid-2">
                          <label className="mc-field">
                            <span>显示名称</span>
                            <input className="insp-input" value={displayNameInput} onChange={(e) => setDisplayNameInput(e.target.value)} />
                          </label>
                          <label className="mc-field">
                            <span>兼容协议</span>
                            <select className="insp-input" value={protocolInput} onChange={(e) => setProtocolInput(e.target.value as WireProtocol)}>
                              {Object.entries(PROTOCOL_LABELS).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
                            </select>
                          </label>
                        </div>
                        <label className="mc-field">
                          <span>接口地址 Base URL</span>
                          <input className="insp-input" value={baseUrlInput} onChange={(e) => setBaseUrlInput(e.target.value)} />
                        </label>
                        <div className="mc-grid-2">
                          <label className="mc-field">
                            <span>QPS 限制 (0.1–100)</span>
                            <input className="insp-input tabular" type="number" step="0.5" min="0.1" max="100" value={qpsInput} onChange={(e) => setQpsInput(e.target.value)} />
                          </label>
                          <label className="mc-field">
                            <span>超时秒数 (10–300)</span>
                            <input className="insp-input tabular" type="number" step="10" min="10" max="300" value={timeoutInput} onChange={(e) => setTimeoutInput(e.target.value)} />
                          </label>
                        </div>

                        <div className="mc-models-box">
                          <div className="insp-row-between">
                            <strong style={{ fontSize: 12 }}>模型目录（{p.models.length}）</strong>
                            <button type="button" className="tool-btn mc-sm" disabled={testingId === p.id} onClick={() => void handleProbe(p)}>
                              <RefreshCw size={12} /> 拉取远端模型
                            </button>
                          </div>
                          <div className="mc-model-list">
                            {p.models.map((m) => {
                              const pKey = `${p.id}::${m.id}`;
                              const priceOpen = editingPriceKey === pKey;
                              const isTokenModel = m.purpose === 'chat' || m.purpose === 'embedding';
                              return (
                                <div key={m.id} className={`mc-model-wrap ${m.enabled ? '' : 'off'}`}>
                                  <div className="mc-model-item">
                                    <label>
                                      <input
                                        type="checkbox"
                                        checked={m.enabled}
                                        onChange={() => {
                                          const next = p.models.map((x) => (x.id === m.id ? { ...x, enabled: !x.enabled } : x));
                                          void saveProvider({ ...p, models: next });
                                        }}
                                      />
                                      <strong>{m.name}</strong>
                                      <code>{m.id}</code>
                                      <span className="insp-pill-gray">{PURPOSE_LABELS[m.purpose]}</span>
                                    </label>
                                    <div className="mc-model-actions">
                                      <button
                                        type="button"
                                        className="mc-price-btn tabular"
                                        title={isTokenModel ? '点击编辑每百万 Token 单价（USD）' : '查看计费说明'}
                                        onClick={() => openPriceEditor(p.id, m)}
                                      >
                                        {m.input_usd_per_1m != null && m.output_usd_per_1m != null
                                          ? `$${m.input_usd_per_1m}/${m.output_usd_per_1m}/1M`
                                          : '未定价 · 设置'}
                                      </button>
                                      <button
                                        type="button"
                                        className="link-btn"
                                        style={{ color: '#94A3B8' }}
                                        onClick={() => {
                                          const next = p.models.filter((x) => x.id !== m.id);
                                          void saveProvider({ ...p, models: next });
                                        }}
                                      >
                                        ✕
                                      </button>
                                    </div>
                                  </div>
                                  {priceOpen && (
                                    <div className="mc-price-editor">
                                      {isTokenModel ? (
                                        <>
                                          <div className="mc-price-grid">
                                            <label className="mc-field">
                                              <span>输入 $/1M</span>
                                              <input className="insp-input tabular" type="number" step="0.001" min="0" placeholder="例：0.27" value={priceIn} onChange={(e) => setPriceIn(e.target.value)} />
                                            </label>
                                            <label className="mc-field">
                                              <span>缓存读 $/1M</span>
                                              <input className="insp-input tabular" type="number" step="0.001" min="0" placeholder="可选，留空同输入" value={priceCache} onChange={(e) => setPriceCache(e.target.value)} />
                                            </label>
                                            <label className="mc-field">
                                              <span>输出 $/1M</span>
                                              <input className="insp-input tabular" type="number" step="0.001" min="0" placeholder="例：1.10" value={priceOut} onChange={(e) => setPriceOut(e.target.value)} />
                                            </label>
                                          </div>
                                          <div className="insp-row-between" style={{ justifyContent: 'flex-end', gap: 6 }}>
                                            <button type="button" className="tool-btn mc-sm" onClick={() => void handleSaveModelPrice(p, m, true)}>清空单价</button>
                                            <button type="button" className="tool-btn mc-sm" onClick={() => setEditingPriceKey(null)}>取消</button>
                                            <button type="button" className="btn-blue mc-sm" onClick={() => void handleSaveModelPrice(p, m)}>保存单价</button>
                                          </div>
                                        </>
                                      ) : (
                                        <div className="insp-row-between">
                                          <span className="insp-muted" style={{ fontSize: 11 }}>生图/视频按次计费暂未接入，系统诚实记为「未定价」（$0.00），不编造价格。</span>
                                          <button type="button" className="tool-btn mc-sm" onClick={() => setEditingPriceKey(null)}>关闭</button>
                                        </div>
                                      )}
                                    </div>
                                  )}
                                </div>
                              );
                            })}
                          </div>
                          <div className="mc-add-model">
                            <input className="insp-input" placeholder="新增模型 ID" value={newModelId} onChange={(e) => setNewModelId(e.target.value)} />
                            <input className="insp-input" placeholder="显示名（可选）" value={newModelName} onChange={(e) => setNewModelName(e.target.value)} />
                            <select className="insp-input" value={newModelPurpose} onChange={(e) => setNewModelPurpose(e.target.value as ModelPurpose)}>
                              {Object.entries(PURPOSE_LABELS).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
                            </select>
                            <button
                              type="button"
                              className="tool-btn"
                              onClick={() => {
                                const mid = newModelId.trim();
                                if (!mid || p.models.some((x) => x.id === mid)) return;
                                const next = [...p.models, { id: mid, name: newModelName.trim() || mid, purpose: newModelPurpose, enabled: true }];
                                setNewModelId('');
                                setNewModelName('');
                                void saveProvider({ ...p, models: next });
                              }}
                            >
                              ＋ 加入
                            </button>
                          </div>
                        </div>
                      </div>
                    )}

                    <div className="insp-row-between" style={{ justifyContent: 'flex-end', gap: 8 }}>
                      <button type="button" className="tool-btn" onClick={() => setExpandedId(null)}>取消</button>
                      <button type="submit" className="btn-blue" disabled={savingId === p.id}>
                        {savingId === p.id ? '保存中…' : '保存供应商'}
                      </button>
                    </div>
                  </form>
                )}
              </div>
            );
          })}

          {/* WeChat Draft-Only Publisher Section */}
          <div className={`mc-row ${wxOpen ? 'open' : ''}`}>
            <div className="mc-row-head">
              <div className="mc-row-info">
                <div className="mc-title-line">
                  <span className={`rf-status-dot status-${wechat?.configured ? 'done' : 'idle'}`} />
                  <strong>微信公众号（仅草稿箱）</strong>
                  <span className="rf-status-pill status-done">物理无群发</span>
                </div>
                <div className="mc-sub-line">
                  <code>/cgi-bin/draft/add</code>
                  {wechat?.extra_id_hint && <span>· AppID {wechat.extra_id_hint}</span>}
                </div>
              </div>
              <div className="mc-row-actions">
                <button type="button" className="tool-btn mc-sm" disabled={testingId === 'wechat'} onClick={() => void handleTestWechat()}>
                  {testingId === 'wechat' ? '检测中…' : '测 Token'}
                </button>
                <button type="button" className={wxOpen ? 'btn-blue mc-sm' : 'tool-btn mc-sm'} onClick={() => setWxOpen((v) => !v)}>
                  {wxOpen ? '收起' : '配置'}
                </button>
              </div>
            </div>
            {notes.wechat && (
              <div className={`insp-invariant-box ${notes.wechat.ok ? 'ok' : ''}`} style={{ padding: '6px 9px', fontSize: 11.5 }}>
                {notes.wechat.ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                <span>{notes.wechat.text}</span>
              </div>
            )}
            {wxOpen && (
              <div className="mc-editor">
                <div className="mc-grid-2">
                  <label className="mc-field">
                    <span>AppID（留空不修改）</span>
                    <input className="insp-input" placeholder={wechat?.extra_id_hint ? `已存 ${wechat.extra_id_hint}` : 'wx...'} value={wxId} onChange={(e) => setWxId(e.target.value)} />
                  </label>
                  <label className="mc-field">
                    <span>AppSecret（只写不回显）</span>
                    <input className="insp-input" type="password" autoComplete="new-password" placeholder={wechat?.key_hint ? `已存 ${wechat.key_hint}` : '粘贴 Secret'} value={wxSec} onChange={(e) => setWxSec(e.target.value)} />
                  </label>
                </div>
                <label className="mc-field">
                  <span>默认封面 thumb_media_id（可选）</span>
                  <input className="insp-input" placeholder="留空则自动上传 900×383 几何默认封面" value={wxThumb} onChange={(e) => setWxThumb(e.target.value)} />
                </label>
                <div className="insp-row-between" style={{ justifyContent: 'flex-end', gap: 8 }}>
                  <button type="button" className="btn-blue" disabled={savingId === 'wechat'} onClick={() => void handleSaveWechat()}>
                    保存微信配置
                  </button>
                </div>
              </div>
            )}
          </div>
            </>
          )}
        </div>
          </>
        )}
      </aside>
    </div>
  );
}
