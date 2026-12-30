import { useCallback, useEffect, useState } from 'react';
import { CheckCircle2, KeyRound, ShieldCheck, X, XCircle } from 'lucide-react';

interface ProviderView {
  configured: boolean;
  key_hint?: string | null;
  base_url?: string | null;
  model?: string | null;
  extra_id_hint?: string | null;
  default_thumb_media_id?: string | null;
}

interface SettingsView {
  env_file_exists: boolean;
  deepseek: ProviderView;
  muse2api: ProviderView;
  wechat: ProviderView;
}

interface Props {
  onClose: () => void;
  onUpdated: () => void;
}

export function SettingsDrawer({ onClose, onUpdated }: Props) {
  const [view, setView] = useState<SettingsView | null>(null);
  const [openGroup, setOpenGroup] = useState<'deepseek' | 'muse2api' | 'wechat'>('muse2api');
  const [busy, setBusy] = useState<string | null>(null);
  const [note, setNote] = useState<Record<string, { ok: boolean; text: string }>>({});

  // Write-only form drafts (never prefilled with plaintext keys)
  const [dsBase, setDsBase] = useState('');
  const [dsModel, setDsModel] = useState('');
  const [dsKey, setDsKey] = useState('');

  const [mBase, setMBase] = useState('');
  const [mModel, setMModel] = useState('');
  const [mKey, setMKey] = useState('');

  const [wxId, setWxId] = useState('');
  const [wxSec, setWxSec] = useState('');
  const [wxThumb, setWxThumb] = useState('');

  const load = useCallback(async () => {
    const res = await fetch('/api/v1/settings');
    if (res.ok) {
      const d: SettingsView = await res.json();
      setView(d);
      setDsBase(d.deepseek.base_url ?? '');
      setDsModel(d.deepseek.model ?? '');
      setMBase(d.muse2api.base_url ?? '');
      setMModel(d.muse2api.model ?? '');
      setWxThumb(d.wechat.default_thumb_media_id ?? '');
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const saveGroup = async (group: 'deepseek' | 'muse2api' | 'wechat') => {
    setBusy(group);
    try {
      const payload =
        group === 'deepseek'
          ? { group, base_url: dsBase, model: dsModel, api_key: dsKey || undefined }
          : group === 'muse2api'
            ? { group, base_url: mBase, model: mModel, api_key: mKey || undefined }
            : { group, app_id: wxId || undefined, app_secret: wxSec || undefined, default_thumb_media_id: wxThumb };
      const res = await fetch('/api/v1/settings', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      setView(d.settings);
      setDsKey('');
      setMKey('');
      setWxId('');
      setWxSec('');
      setNote((prev) => ({ ...prev, [group]: { ok: true, text: d.message } }));
      onUpdated();
    } catch (e) {
      setNote((prev) => ({ ...prev, [group]: { ok: false, text: e instanceof Error ? e.message : '保存失败' } }));
    } finally {
      setBusy(null);
    }
  };

  const testGroup = async (target: 'deepseek' | 'muse2api' | 'wechat') => {
    setBusy(`test_${target}`);
    try {
      const res = await fetch('/api/v1/settings/test', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target }),
      });
      const d = await res.json();
      setNote((prev) => ({ ...prev, [target]: { ok: Boolean(d.ok), text: d.message || '检测完成' } }));
    } catch (e) {
      setNote((prev) => ({ ...prev, [target]: { ok: false, text: e instanceof Error ? e.message : '检测失败' } }));
    } finally {
      setBusy(null);
    }
  };

  const renderNote = (group: string) => {
    const n = note[group];
    if (!n) return null;
    return (
      <div className={`insp-invariant-box ${n.ok ? 'ok' : ''}`} style={{ padding: '7px 9px', fontSize: 11.5 }}>
        {n.ok ? <CheckCircle2 size={14} /> : <XCircle size={14} />}
        <span>{n.text}</span>
      </div>
    );
  };

  return (
    <div className="modal-backdrop right" onClick={onClose}>
      <aside className="asst-drawer" onClick={(e) => e.stopPropagation()} aria-label="模型与凭据设置">
        <div className="diff-head">
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <KeyRound size={17} color="#2563EB" />
            <div>
              <h2>模型与凭据设置</h2>
              <span>只写凭据模式 · 写入本机 .env</span>
            </div>
          </div>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭设置">
            <X size={18} />
          </button>
        </div>

        <div className="insp-invariant-box" style={{ fontSize: 11.5 }}>
          <ShieldCheck size={15} />
          <span>接口永不回传明文 Key（仅显示脱敏尾号），留空保存代表保持原值不变；`.env` 已被 `.gitignore` 排除。</span>
        </div>

        <div style={{ flex: 1, minHeight: 0, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 10 }}>
          {/* Muse2API */}
          <div className="insp-item" style={{ gap: 8 }}>
            <button type="button" className="insp-row-between" style={{ border: 'none', background: 'none', padding: 0, cursor: 'pointer', width: '100%' }} onClick={() => setOpenGroup('muse2api')}>
              <strong style={{ fontSize: 13 }}>Muse2API 封面生图</strong>
              <span className={`rf-status-pill status-${view?.muse2api.configured ? 'done' : 'dormant'}`}>
                {view?.muse2api.configured ? `已配置 ${view.muse2api.key_hint ?? ''}` : '未配置'}
              </span>
            </button>
            {openGroup === 'muse2api' && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
                <input className="insp-input" value={mBase} onChange={(e) => setMBase(e.target.value)} placeholder="Base URL（例如 https://muse.yuncai.site/v1）" />
                <input className="insp-input" value={mModel} onChange={(e) => setMModel(e.target.value)} placeholder="模型名（默认 muse-image）" />
                <input className="insp-input" type="password" autoComplete="new-password" value={mKey} onChange={(e) => setMKey(e.target.value)} placeholder={view?.muse2api.configured ? `已存 ${view.muse2api.key_hint}（留空不覆盖）` : '输入 MUSE2API_API_KEY'} />
                <div className="insp-row-between">
                  <button type="button" className="tool-btn" disabled={busy !== null} onClick={() => void testGroup('muse2api')}>
                    {busy === 'test_muse2api' ? '检测中…' : '测一下'}
                  </button>
                  <button type="button" className="btn-blue" disabled={busy !== null} onClick={() => void saveGroup('muse2api')}>
                    {busy === 'muse2api' ? '保存中…' : '保存并热生效'}
                  </button>
                </div>
                {renderNote('muse2api')}
              </div>
            )}
          </div>

          {/* DeepSeek */}
          <div className="insp-item" style={{ gap: 8 }}>
            <button type="button" className="insp-row-between" style={{ border: 'none', background: 'none', padding: 0, cursor: 'pointer', width: '100%' }} onClick={() => setOpenGroup('deepseek')}>
              <strong style={{ fontSize: 13 }}>DeepSeek 搜索与写作</strong>
              <span className={`rf-status-pill status-${view?.deepseek.configured ? 'done' : 'dormant'}`}>
                {view?.deepseek.configured ? `已配置 ${view.deepseek.key_hint ?? ''}` : '未配置'}
              </span>
            </button>
            {openGroup === 'deepseek' && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
                <input className="insp-input" value={dsBase} onChange={(e) => setDsBase(e.target.value)} placeholder="https://api.deepseek.com" />
                <input className="insp-input" value={dsModel} onChange={(e) => setDsModel(e.target.value)} placeholder="deepseek-chat" />
                <input className="insp-input" type="password" autoComplete="new-password" value={dsKey} onChange={(e) => setDsKey(e.target.value)} placeholder={view?.deepseek.configured ? `已存 ${view.deepseek.key_hint}（留空不覆盖）` : '输入 DEEPSEEK_API_KEY'} />
                <div className="insp-row-between">
                  <button type="button" className="tool-btn" disabled={busy !== null} onClick={() => void testGroup('deepseek')}>
                    {busy === 'test_deepseek' ? '检测中…' : '测一下'}
                  </button>
                  <button type="button" className="btn-blue" disabled={busy !== null} onClick={() => void saveGroup('deepseek')}>
                    {busy === 'deepseek' ? '保存中…' : '保存'}
                  </button>
                </div>
                {renderNote('deepseek')}
              </div>
            )}
          </div>

          {/* WeChat Draft-Only */}
          <div className="insp-item" style={{ gap: 8 }}>
            <button type="button" className="insp-row-between" style={{ border: 'none', background: 'none', padding: 0, cursor: 'pointer', width: '100%' }} onClick={() => setOpenGroup('wechat')}>
              <strong style={{ fontSize: 13 }}>微信公众号（仅草稿箱）</strong>
              <span className={`rf-status-pill status-${view?.wechat.configured ? 'done' : 'dormant'}`}>
                {view?.wechat.configured ? `已配置 ${view.wechat.extra_id_hint ?? ''}` : '未配置'}
              </span>
            </button>
            {openGroup === 'wechat' && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
                <input className="insp-input" autoComplete="off" value={wxId} onChange={(e) => setWxId(e.target.value)} placeholder={view?.wechat.extra_id_hint ? `已存 AppID ${view.wechat.extra_id_hint}（留空不覆盖）` : '输入 WECHAT_APP_ID'} />
                <input className="insp-input" type="password" autoComplete="new-password" value={wxSec} onChange={(e) => setWxSec(e.target.value)} placeholder={view?.wechat.key_hint ? `已存 Secret ${view.wechat.key_hint}（留空不覆盖）` : '输入 WECHAT_APP_SECRET'} />
                <input className="insp-input" value={wxThumb} onChange={(e) => setWxThumb(e.target.value)} placeholder="可选默认封面 thumb_media_id" />
                <div className="insp-row-between">
                  <button type="button" className="tool-btn" disabled={busy !== null} onClick={() => void testGroup('wechat')}>
                    {busy === 'test_wechat' ? '检测中…' : '测一下 Token'}
                  </button>
                  <button type="button" className="btn-blue" disabled={busy !== null} onClick={() => void saveGroup('wechat')}>
                    {busy === 'wechat' ? '保存中…' : '保存'}
                  </button>
                </div>
                {renderNote('wechat')}
              </div>
            )}
          </div>
        </div>
      </aside>
    </div>
  );
}
