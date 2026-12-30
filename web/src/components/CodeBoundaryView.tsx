import { useMemo, useState } from 'react';
import { CheckCircle2, ShieldAlert, XCircle } from 'lucide-react';
import type { CrateManifest } from '../types';

interface Props {
  manifest: CrateManifest | null;
  highlightCrate: string | null;
  onSelectCrate: (name: string | null) => void;
}

const LAYER_META: Record<string, { title: string; en: string; color: string }> = {
  service: { title: '服务层', en: 'Services · 独立进程入口', color: '#2563EB' },
  core: { title: '核心领域', en: 'Core · 零 I/O 内核', color: '#0D9488' },
  contract: { title: '端口与契约', en: 'Contracts · 六边形边界', color: '#7C3AED' },
  adapter: { title: '外部适配器', en: 'Adapters · 可插拔实现', color: '#D97706' },
  infra: { title: '横切关注点', en: 'Observability', color: '#64748B' },
};

export function CodeBoundaryView({ manifest, highlightCrate, onSelectCrate }: Props) {
  const [selected, setSelected] = useState<string | null>(highlightCrate);
  const activeName = selected ?? highlightCrate;

  const activeCrate = useMemo(
    () => manifest?.crates.find((c) => c.name === activeName) ?? null,
    [manifest, activeName]
  );

  const dependents = useMemo(() => {
    if (!manifest || !activeName) return [];
    return manifest.crates.filter((c) => c.deps.includes(activeName)).map((c) => c.name);
  }, [manifest, activeName]);

  if (!manifest) {
    return <div className="subview-loading">正在从 Rust workspace 实时解析 Cargo.toml 依赖图…</div>;
  }

  const byLayer = (layers: string[]) => manifest.crates.filter((c) => layers.includes(c.layer));
  const isRelated = (name: string) => {
    if (!activeName) return true;
    return name === activeName || activeCrate?.deps.includes(name) || dependents.includes(name);
  };

  return (
    <div className="cb-shell">
      <div className="cb-fitness-bar">
        <div className="cb-kpi">
          <strong>{manifest.crate_count}</strong>
          <span>Workspace Crates</span>
        </div>
        <div className="cb-kpi">
          <strong>{manifest.edge_count}</strong>
          <span>真实编译依赖边</span>
        </div>
        <div className={`cb-check ${manifest.fitness.domain_core_zero_io ? 'pass' : 'fail'}`}>
          {manifest.fitness.domain_core_zero_io ? <CheckCircle2 size={15} /> : <XCircle size={15} />}
          <span>domain-core 零 I/O 约束</span>
        </div>
        <div className={`cb-check ${manifest.fitness.freepublish_absent ? 'pass' : 'fail'}`}>
          {manifest.fitness.freepublish_absent ? <CheckCircle2 size={15} /> : <ShieldAlert size={15} />}
          <span>零 /cgi-bin/freepublish 扫描</span>
        </div>
        {activeName && (
          <button
            type="button"
            className="btn-clear"
            onClick={() => {
              setSelected(null);
              onSelectCrate(null);
            }}
          >
            清除 X 光高亮 ({activeName})
          </button>
        )}
      </div>

      <div className="cb-columns">
        {[
          { key: 'left', head: LAYER_META.service, items: byLayer(['service']) },
          { key: 'mid', head: { title: '核心与契约', en: 'Core & Contracts · 单向收敛', color: '#0D9488' }, items: byLayer(['core', 'contract']) },
          { key: 'right', head: LAYER_META.adapter, items: byLayer(['adapter', 'infra']) },
        ].map((col) => (
          <div key={col.key} className="cb-col">
            <div className="cb-col-head">
              <span className="cb-dot" style={{ backgroundColor: col.head.color }} />
              <strong>{col.head.title}</strong>
              <small>{col.head.en}</small>
            </div>
            <div className="cb-card-list">
              {col.items.map((c) => {
                const isActive = activeName === c.name;
                const dimmed = Boolean(activeName) && !isRelated(c.name);
                return (
                  <button
                    key={c.name}
                    type="button"
                    className={`cb-card ${isActive ? 'selected' : ''} ${dimmed ? 'dimmed' : ''} ${c.zero_io ? 'zero-io' : ''}`}
                    onClick={() => {
                      const next = isActive ? null : c.name;
                      setSelected(next);
                      onSelectCrate(next);
                    }}
                  >
                    <div className="cb-card-top">
                      <strong>{c.name}</strong>
                      {c.zero_io && <span className="cb-zero-badge">零 I/O</span>}
                      <span className="cb-layer-tag">{c.layer}</span>
                    </div>
                    <p className="cb-desc">{c.description}</p>
                    <div className="cb-meta tabular">
                      <span>{c.files} 文件 · {c.loc} 行</span>
                      <span>依赖 {c.deps.length}</span>
                    </div>
                    {isActive && (
                      <div className="cb-rel">
                        <div>
                          <span>依赖 →</span>
                          {c.deps.length === 0 ? ' 无内部依赖' : c.deps.join(' · ')}
                        </div>
                        <div>
                          <span>被依赖 ←</span>
                          {dependents.length === 0 ? ' 顶层入口' : dependents.join(' · ')}
                        </div>
                      </div>
                    )}
                  </button>
                );
              })}
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}
