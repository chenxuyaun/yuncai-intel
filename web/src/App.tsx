import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { extractDraftModelLabel } from './utils/traceHelpers';
import {
  IMAGE_BATCH_EDGES,
  IMAGE_BATCH_LANES,
  IMAGE_BATCH_NODES,
  XHS_CARD_EDGES,
  XHS_CARD_LANES,
  XHS_CARD_NODES,
  type WorkflowKind,
} from './data/workflowCatalog';
import {
  AUTH_REQUIRED_EVENT,
  getGatewayToken,
  setGatewayToken,
  withQueryToken,
} from './utils/apiAuth';
import { StudioImagePanel } from './components/StudioImagePanel';
import {
  Background,
  BackgroundVariant,
  Controls,
  MarkerType,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
  type Edge,
  type Node,
} from '@xyflow/react';
import '@xyflow/react/dist/style.css';
import {
  Activity,
  ChevronLeft,
  ChevronRight,
  Compass,
  GitCompare,
  Layers,
  MessageSquareText,
  Network,
  Pause,
  Play,
  Plus,
  Search,
  Settings,
  Sparkles,
  X,
} from 'lucide-react';
import {
  ARCH_EDGES,
  ARCH_NODES,
  LANES,
  WALKTHROUGH_STEPS,
  type RuntimeStatus,
  type ViewLens,
} from './data/archData';
import type { CrateManifest, EventFrameLite, HealthDto, RunSummary, RunTraceData } from './types';
import { ArchNodeCard, LaneGroupNode, type ArchNodeData, type FanoutSquare, type LaneNodeData } from './components/ArchNodeCard';
import { NodeInspector } from './components/NodeInspector';
import { TimelineWaterfall } from './components/TimelineWaterfall';
import { ForkDiffModal } from './components/ForkDiffModal';
import { CodeBoundaryView } from './components/CodeBoundaryView';
import { DeploymentView } from './components/DeploymentView';
import { SettingsDrawer } from './components/SettingsDrawer';
import { ChatWorkbench } from './components/ChatWorkbench';

const NODE_TYPES = {
  archNode: ArchNodeCard,
  laneNode: LaneGroupNode,
};

const CARD_W = 258;
const CARD_GAP_X = 88;
const LANE_RAIL_W = 148;
const LANE_PAD_X = 24;
const LANE_PAD_Y = 20;
const LANE_H = 236;
const LANE_GAP_Y = 38;

const QUICK_PROMPTS = [
  '提炼 3 条最硬的数据结论（标 [E#]）',
  '给我 5 个抓人的公众号标题',
  '指出这篇文章的逻辑薄弱点',
  '改成小红书图文文案',
] as const;

interface ChatMsg {
  id: string;
  role: 'user' | 'assistant';
  content: string;
  meta?: string;
  plan?: string[];
  steps?: string[];
  tools?: { tool: string; ok: boolean; summary: string; diff?: string }[];
  approvalRunId?: string | null;
}

function FlowCanvasInner({
  nodes,
  edges,
  onSelectNode,
  focusRequest,
}: {
  nodes: Node[];
  edges: Edge[];
  onSelectNode: (id: string) => void;
  focusRequest: { id: string; tick: number } | null;
}) {
  const { fitView, setCenter, getNode } = useReactFlow();

  useEffect(() => {
    const t = window.setTimeout(() => {
      void fitView({ padding: 0.08, duration: 220 });
    }, 60);
    return () => window.clearTimeout(t);
  }, [fitView]);

  useEffect(() => {
    if (!focusRequest) return;
    const n = getNode(focusRequest.id);
    if (!n) return;
    const cx = n.position.x + CARD_W / 2;
    const cy = n.position.y + 72;
    const reduced = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
    void setCenter(cx, cy, { zoom: 1.0, duration: reduced ? 0 : 280 });
  }, [focusRequest, getNode, setCenter]);

  return (
    <ReactFlow
      nodes={nodes}
      edges={edges}
      nodeTypes={NODE_TYPES}
      nodesDraggable={false}
      nodesConnectable={false}
      elementsSelectable
      panOnScroll
      minZoom={0.45}
      maxZoom={1.6}
      proOptions={{ hideAttribution: true }}
      onNodeClick={(_e, node) => {
        if (node.type === 'archNode') onSelectNode(node.id);
      }}
      onPaneClick={() => {}}
    >
      <Background variant={BackgroundVariant.Dots} gap={20} size={1.1} color="#CBD5E1" />
      <Controls showInteractive={false} position="bottom-right" className="rf-controls-clean" />
    </ReactFlow>
  );
}

export default function App() {
  const [viewMode, setViewMode] = useState<'chat' | 'system'>(() => {
    const h = window.location.hash;
    if (h === '#trace' || h === '#deployment' || h === '#crates') return 'system';
    return 'chat';
  });
  const [lens, setLens] = useState<ViewLens>(() => {
    const h = window.location.hash;
    if (h === '#deployment') return 'deployment';
    if (h === '#crates') return 'crates';
    return 'trace';
  });
  const [health, setHealth] = useState<HealthDto | null>(null);
  const [runs, setRuns] = useState<RunSummary[]>([]);
  const [activeRunId, setActiveRunId] = useState<string | null>(null);
  const activeRunIdRef = useRef<string | null>(null);
  const clearedForNewChatRef = useRef(false);
  useEffect(() => {
    activeRunIdRef.current = activeRunId;
  }, [activeRunId]);
  const [trace, setTrace] = useState<RunTraceData | null>(null);
  const [manifest, setManifest] = useState<CrateManifest | null>(null);
  const [wsLive, setWsLive] = useState(false);
  const [events, setEvents] = useState<EventFrameLite[]>([]);
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>('outbox');
  const [showAdr, setShowAdr] = useState(false);
  const [animatePulse, setAnimatePulse] = useState(true);
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [walkIdx, setWalkIdx] = useState<number | null>(null);
  const [diffOpen, setDiffOpen] = useState(false);
  const [newRunOpen, setNewRunOpen] = useState(false);
  const [topicInput, setTopicInput] = useState('');
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [highlightCrate, setHighlightCrate] = useState<string | null>(null);
  const [focusRequest, setFocusRequest] = useState<{ id: string; tick: number } | null>(null);
  const [mobileMode, setMobileMode] = useState<'list' | 'canvas'>('list');

  // Assistant & settings drawers
  const [asstOpen, setAsstOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [newRunKind, setNewRunKind] = useState<WorkflowKind>('intel_article');
  const [imgCount, setImgCount] = useState(2);
  const [imgSize, setImgSize] = useState('1024x576');
  const [imgStyle, setImgStyle] = useState('');
  const [imgExpand, setImgExpand] = useState(true);
  const [chatMsgs, setChatMsgs] = useState<ChatMsg[]>([]);
  const [chatInput, setChatInput] = useState('');
  const [chatSearch, setChatSearch] = useState(false);
  const [chatExecTools, setChatExecTools] = useState(true);
  const [chatBusy, setChatBusy] = useState(false);
  const [patchingBlock, setPatchingBlock] = useState<{ index: number; isImage: boolean } | null>(null);
  const [wechatPushError, setWechatPushError] = useState<string | null>(null);
  const [revisionCount, setRevisionCount] = useState(0);
  const [regenBusyKey, setRegenBusyKey] = useState<string | null>(null);
  const [coverRev, setCoverRev] = useState(0);
  const skipMsgHydrateRunRef = useRef<string | null>(null);
  const [authModalOpen, setAuthModalOpen] = useState(false);
  const [authTokenInput, setAuthTokenInput] = useState(() => getGatewayToken());

  useEffect(() => {
    const onAuth = () => setAuthModalOpen(true);
    window.addEventListener(AUTH_REQUIRED_EVENT, onAuth);
    return () => window.removeEventListener(AUTH_REQUIRED_EVENT, onAuth);
  }, []);

  useEffect(() => {
    window.location.hash = viewMode === 'chat' ? '' : `#${lens}`;
  }, [lens, viewMode]);

  // Honor prefers-reduced-motion
  useEffect(() => {
    if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) {
      setAnimatePulse(false);
    }
  }, []);

  // Keyboard shortcuts
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setSearchOpen((o) => !o);
      }
      if (e.key === 'Escape') {
        setSearchOpen(false);
        setDiffOpen(false);
        setNewRunOpen(false);
        setWalkIdx(null);
      }
      if (walkIdx !== null) {
        if (e.key === 'ArrowRight') setWalkIdx((i) => (i === null ? 0 : (i + 1) % WALKTHROUGH_STEPS.length));
        if (e.key === 'ArrowLeft') setWalkIdx((i) => (i === null ? 0 : (i - 1 + WALKTHROUGH_STEPS.length) % WALKTHROUGH_STEPS.length));
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [walkIdx]);

  const fetchOverview = useCallback(async () => {
    try {
      const [h, o, m] = await Promise.all([
        fetch('/api/v1/health'),
        fetch('/api/v1/command/overview'),
        fetch('/api/v1/architecture/manifest'),
      ]);
      if (h.ok) setHealth(await h.json());
      if (m.ok) setManifest(await m.json());
      if (o.ok) {
        const d = await o.json();
        const list: RunSummary[] = d.runs ?? [];
        setRuns(list);
        if (!activeRunId && !clearedForNewChatRef.current && list.length > 0) setActiveRunId(list[0].id);
      }
    } catch {
      setError('无法连接 intel-gateway（127.0.0.1:8088）');
    }
  }, [activeRunId]);

  useEffect(() => {
    void fetchOverview();
  }, [fetchOverview]);

  const fetchTrace = useCallback(async (runId: string) => {
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(runId)}/trace`);
      if (!res.ok) return;
      const data: RunTraceData = await res.json();
      if (activeRunIdRef.current === runId) {
        setTrace(data);
      }
    } catch {
      /* ignore transient */
    }
  }, []);

  const fetchRunRevisions = useCallback(async (runId: string) => {
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(runId)}/article/revisions`);
      if (!res.ok) return;
      const d = await res.json();
      if (activeRunIdRef.current === runId) {
        setRevisionCount(Number(d.count ?? 0));
      }
    } catch {
      /* ignore */
    }
  }, []);

  const fetchRunMessages = useCallback(async (runId: string) => {
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(runId)}/messages`);
      if (!res.ok) return;
      const d = await res.json();
      if (activeRunIdRef.current !== runId || !Array.isArray(d.messages)) return;
      const hydrated: ChatMsg[] = d.messages.map(
        (m: {
          id: string;
          role: 'user' | 'assistant';
          content: string;
          meta?: {
            tools?: { tool: string; ok: boolean; summary: string }[];
            approval_run_id?: string | null;
          };
        }) => ({
          id: m.id,
          role: m.role,
          content: m.content,
          tools: Array.isArray(m.meta?.tools) ? m.meta!.tools : undefined,
          approvalRunId: m.meta?.approval_run_id ?? null,
        })
      );
      setChatMsgs(hydrated);
    } catch {
      /* ignore */
    }
  }, []);

  useEffect(() => {
    if (!activeRunId) {
      setTrace(null);
      setRevisionCount(0);
      return;
    }
    activeRunIdRef.current = activeRunId;
    setTrace((prev) => (prev?.run.id === activeRunId ? prev : null));
    void fetchTrace(activeRunId);
    void fetchRunRevisions(activeRunId);
    if (skipMsgHydrateRunRef.current === activeRunId) {
      skipMsgHydrateRunRef.current = null;
    } else {
      void fetchRunMessages(activeRunId);
    }
  }, [activeRunId, fetchTrace, fetchRunRevisions, fetchRunMessages]);

  // Real WebSocket push from PG18 (single persistent socket, race-free)
  useEffect(() => {
    let closed = false;
    let current: WebSocket | null = null;
    let retryTimer: number | null = null;
    const connect = () => {
      if (closed) return;
      const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const socket = new WebSocket(withQueryToken(`${proto}//${window.location.host}/ws/command`));
      current = socket;
      socket.onopen = () => {
        if (!closed && current === socket) setWsLive(true);
      };
      socket.onclose = () => {
        if (closed || current !== socket) return;
        setWsLive(false);
        retryTimer = window.setTimeout(connect, 2500);
      };
      socket.onerror = () => {
        /* onclose handles reconnect */
      };
      socket.onmessage = (ev) => {
        if (closed || current !== socket) return;
        setWsLive(true);
        try {
          const d = JSON.parse(ev.data);
          if (Array.isArray(d.runs)) {
            setRuns(d.runs);
            if (!activeRunIdRef.current && !clearedForNewChatRef.current && d.runs.length > 0) setActiveRunId(d.runs[0].id);
          }
        } catch {
          /* ignore */
        }
      };
    };
    connect();
    return () => {
      closed = true;
      if (retryTimer) window.clearTimeout(retryTimer);
      current?.close();
      current = null;
    };
  }, []);

  // Auto-refresh trace gently while any pipeline stage or NATS consumer is active
  useEffect(() => {
    if (!activeRunId) return;
    const matchedSummary = runs.find((r) => r.id === activeRunId);
    const traceMatches = trace?.run.id === activeRunId;
    const effectiveStatus = traceMatches ? trace?.run.status : matchedSummary?.status;
    const rawS = traceMatches ? trace?.nats?.streams?.find((s) => s.name === 'STREAM_RAW') : undefined;
    const con = rawS?.consumers?.[0];
    const natsBusy = (con?.num_pending ?? 0) > 0 || (con?.num_ack_pending ?? 0) > 0;
    const runBusy = [
      'planned',
      'collecting',
      'decomposing',
      'freezing',
      'drafting',
      'expanding_prompt',
      'planning_cards',
      'generating_images',
    ].includes(effectiveStatus ?? '');
    if (!natsBusy && !runBusy && traceMatches) return;
    const t = window.setTimeout(() => {
      void fetchTrace(activeRunId);
    }, 2000);
    return () => window.clearTimeout(t);
  }, [activeRunId, trace, runs, fetchTrace]);

  // SSE subscription for selected run
  useEffect(() => {
    if (!activeRunId) return;
    setEvents([]);
    const es = new EventSource(withQueryToken(`/api/v1/runs/${encodeURIComponent(activeRunId)}/stream`));
    const onEv = (ev: MessageEvent) => {
      try {
        const f: EventFrameLite = JSON.parse(ev.data);
        if (f.event_type === 'TEXT_MESSAGE_CONTENT') return;
        setEvents((p) => (p.some((x) => x.seq === f.seq) ? p : [...p, f].slice(-40)));
        if (['STEP_FINISHED', 'STATE_DELTA', 'approval_required', 'RUN_FINISHED', 'RUN_ERROR'].includes(f.event_type)) {
          void fetchTrace(activeRunId);
          void fetchOverview();
        }
      } catch {
        /* ignore */
      }
    };
    for (const t of ['RUN_STARTED', 'STEP_STARTED', 'STEP_FINISHED', 'STATE_DELTA', 'approval_required', 'RUN_FINISHED', 'RUN_ERROR']) {
      es.addEventListener(t, onEv as EventListener);
    }
    return () => es.close();
  }, [activeRunId, fetchOverview, fetchTrace]);

  // Flash notice auto-clear
  useEffect(() => {
    if (!notice) return;
    const t = window.setTimeout(() => setNotice(null), 4000);
    return () => window.clearTimeout(t);
  }, [notice]);

  // Sync walkthrough step -> focus & select node
  useEffect(() => {
    if (walkIdx === null) return;
    const step = WALKTHROUGH_STEPS[walkIdx];
    if (!step) return;
    setSelectedNodeId(step.nodeId);
    setFocusRequest({ id: step.nodeId, tick: Date.now() });
  }, [walkIdx]);

  const isForkRun = useMemo(
    () => Boolean(trace?.checkpoints.some((c) => c.node_name === 'fork_from_bundle')),
    [trace]
  );

  const isImageRun = trace?.run.workflow_kind === 'image_batch';
  const isXhsRun = trace?.run.workflow_kind === 'xhs_card';
  const isStudioRun = isImageRun || isXhsRun;
  const activeNodesDef = isXhsRun ? XHS_CARD_NODES : isImageRun ? IMAGE_BATCH_NODES : ARCH_NODES;
  const activeEdgesDef = isXhsRun ? XHS_CARD_EDGES : isImageRun ? IMAGE_BATCH_EDGES : ARCH_EDGES;

  // Real 1->N fan-out matrix squares for intel-decomposer
  const decomposerFanout = useMemo<FanoutSquare[]>(() => {
    if (!trace || trace.snapshots.length === 0) return [];
    const docSnapIds = new Set(trace.documents.map((d) => d.snapshot_id));
    const dlq = trace.nats?.streams?.find((s) => s.name === 'STREAM_DLQ')?.messages ?? 0;
    return trace.snapshots.map((s, idx) => {
      const hasDoc = docSnapIds.has(s.id);
      const state: FanoutSquare['state'] = hasDoc
        ? 'done'
        : trace.run.status === 'decomposing'
          ? 'wait'
          : dlq > 0 && idx === trace.snapshots.length - 1
            ? 'error'
            : 'wait';
      return {
        id: s.id,
        state,
        title: `${s.canonical_url} · ${hasDoc ? '已清洗入库' : '未完成拆解'}`,
      };
    });
  }, [trace]);

  // Real cryptographic hash mismatch check (article edited after Ed25519 approval)
  const approvalInvalidated = useMemo(() => {
    const art = trace?.run.article;
    if (!art || !trace?.audits?.length) return null;
    const lastGrant = trace.audits.find(
      (a) => a.action === 'approval_granted_ed25519' && a.resource_id === art.id
    );
    if (!lastGrant) return null;
    const signedHash = typeof lastGrant.payload?.article_sha256 === 'string' ? lastGrant.payload.article_sha256 : '';
    if (!signedHash || signedHash === art.article_sha256) return null;
    return { signedHash, currentHash: art.article_sha256 };
  }, [trace]);

  // Compute honest runtime statuses for active workflow nodes
  const nodeStatuses = useMemo<Record<string, RuntimeStatus>>(() => {
    const out: Record<string, RuntimeStatus> = {};
    for (const n of activeNodesDef) out[n.id] = 'idle';
    if (!trace) {
      out.gateway = health?.ok ? 'done' : 'idle';
      out.nats = 'idle';
      return out;
    }
    const st = trace.run.status;
    if (isXhsRun) {
      const hasPlan = trace.checkpoints.some((cp) => cp.node_name === 'plan_xhs_cards');
      const hasGen = trace.checkpoints.some((cp) => cp.node_name === 'generate_xhs_cards');
      const imgCount = Array.isArray((trace.run.artifact_json as { images?: unknown[] } | null)?.images)
        ? (trace.run.artifact_json as { images: unknown[] }).images.length
        : 0;
      out.gateway = health?.ok ? 'done' : 'error';
      out.orchestrator = st === 'failed' || st === 'interrupted' ? 'error' : st === 'planned' ? 'active' : 'done';
      out['xhs-plan'] = hasPlan ? 'done' : st === 'planning_cards' ? 'active' : 'idle';
      out['xhs-render'] = hasGen ? 'done' : st === 'generating_images' ? 'active' : st === 'failed' || st === 'interrupted' ? 'error' : 'idle';
      out['xhs-gallery'] = imgCount > 0 ? 'done' : st === 'completed' ? 'done' : 'idle';
      return out;
    }
    if (isImageRun) {
      const hasExpandCp = trace.checkpoints.some((cp) => cp.node_name === 'expand_prompt');
      const hasGenCp = trace.checkpoints.some((cp) => cp.node_name === 'generate_images');
      const imgCount = Array.isArray((trace.run.artifact_json as { images?: unknown[] } | null)?.images)
        ? ((trace.run.artifact_json as { images: unknown[] }).images.length)
        : 0;
      out.gateway = health?.ok ? 'done' : 'error';
      out.orchestrator = st === 'failed' || st === 'interrupted' ? 'error' : st === 'planned' ? 'active' : 'done';
      out['prompt-expand'] = hasExpandCp ? 'done' : st === 'expanding_prompt' ? 'active' : st === 'completed' ? 'skipped' : 'idle';
      out['image-gen'] = hasGenCp ? 'done' : st === 'generating_images' ? 'active' : st === 'failed' || st === 'interrupted' ? 'error' : 'idle';
      out['seaweedfs-studio'] = imgCount > 0 ? 'done' : st === 'completed' ? 'done' : 'idle';
      return out;
    }
    const c = trace.counts;
    const forkSkip = isForkRun && trace.checkpoints.every((cp) => cp.node_name !== 'collect');

    out.gateway = health?.ok ? 'done' : 'error';
    out.orchestrator = st === 'failed' || st === 'interrupted' ? 'error' : st === 'planned' ? 'active' : 'done';
    out.ingestor = forkSkip ? 'skipped' : c.snapshots > 0 ? 'done' : st === 'collecting' ? 'active' : 'idle';
    out.seaweedfs = forkSkip ? 'skipped' : c.snapshots > 0 ? 'done' : st === 'collecting' ? 'active' : 'idle';
    out.outbox = forkSkip ? 'skipped' : c.outbox_total > 0 ? (c.outbox_published >= c.outbox_total ? 'done' : 'wait') : 'idle';

    const rawS = trace.nats?.streams?.find((s) => s.name === 'STREAM_RAW');
    const dlqS = trace.nats?.streams?.find((s) => s.name === 'STREAM_DLQ');
    const con = rawS?.consumers?.[0];
    if (trace.nats?.available) {
      if ((dlqS?.messages ?? 0) > 0) out.nats = 'error';
      else if ((con?.num_pending ?? 0) > 0 || (con?.num_ack_pending ?? 0) > 0) out.nats = 'active';
      else out.nats = c.outbox_total > 0 ? 'done' : 'idle';
    }

    out.decomposer = forkSkip ? 'skipped' : c.documents > 0 ? 'done' : st === 'decomposing' ? 'active' : 'idle';
    out.kb = forkSkip ? 'skipped' : c.verified_claims > 0 ? 'done' : st === 'decomposing' ? 'active' : 'idle';
    out.evidence = trace.run.evidence_bundle ? 'done' : st === 'freezing' ? 'active' : 'idle';
    out.writer = trace.run.article ? 'done' : st === 'drafting' ? 'active' : 'idle';
    out.ed25519 =
      st === 'awaiting_human_approval'
        ? 'wait'
        : st === 'draft_pushed'
          ? 'done'
          : st === 'rejected'
            ? 'error'
            : 'idle';
    out['wechat-draft'] = st === 'draft_pushed' ? 'done' : 'idle';
    return out;
  }, [trace, health, isForkRun, isImageRun, isXhsRun, activeNodesDef]);

  const nodeMetric = useCallback(
    (id: string): string => {
      if (!trace) return '—';
      const c = trace.counts;
      const r = trace.run;
      const cp = (name: string) => trace.checkpoints.find((x) => x.node_name === name);
      switch (id) {
        case 'gateway':
          return wsLive ? 'WS 实时 · 已脱敏' : 'WS 未连';
        case 'orchestrator':
          return `轮次 ${r.usage.turns_used}/${r.budget.max_turns} · $${r.usage.cost_usd.toFixed(4)}`;
        case 'ingestor': {
          const x = cp('collect');
          if (isForkRun && !x) return 'SKIPPED · 分叉跳过';
          return x ? `${c.snapshots} 快照 · ${x.latency_ms}ms` : `${c.snapshots} 快照`;
        }
        case 'seaweedfs':
          return isForkRun && !cp('collect') ? '复用已冻结底稿' : `${c.snapshots} 个 .zst`;
        case 'outbox':
          return c.outbox_total > 0 ? `已投递 ${c.outbox_published}/${c.outbox_total}` : '—';
        case 'nats': {
          if (!trace.nats?.available) return '监控未接入';
          const rawS = trace.nats.streams?.find((s) => s.name === 'STREAM_RAW');
          const dlqS = trace.nats.streams?.find((s) => s.name === 'STREAM_DLQ');
          const con = rawS?.consumers?.[0];
          return con ? `ACK ${con.ack_floor}/${rawS?.messages ?? 0} · DLQ ${dlqS?.messages ?? 0}` : `${trace.nats.total_messages ?? 0} msg`;
        }
        case 'decomposer': {
          const x = cp('decompose_and_verify');
          if (isForkRun && !x) return 'SKIPPED · 0ms';
          return x ? `${c.documents}→${c.chunks} 块 · ${(x.latency_ms / 1000).toFixed(2)}s` : `${c.documents} 文档`;
        }
        case 'kb':
          return `核验 ${c.verified_claims}/${c.claims} · 矛盾 ${c.contradictions}`;
        case 'evidence':
          return r.evidence_bundle ? `锁定 ${r.evidence_bundle.items.length} 卡 · ${r.evidence_bundle.bundle_sha256.slice(0, 8)}…` : '未冻结';
        case 'writer': {
          const x = cp('draft_and_review');
          if (!r.article) return '等待成稿';
          const m = extractDraftModelLabel(x?.summary);
          return `引用 ${Math.round(r.article.citation_coverage * 100)}%${x ? ` · ${(x.latency_ms / 1000).toFixed(2)}s` : ''}${m ? ` · ${m}` : ''}`;
        }
        case 'ed25519':
          return r.status === 'awaiting_human_approval'
            ? '等待签名批准'
            : r.status === 'rejected'
              ? '已驳回 · 已入审计链'
              : `审计链 ${trace.audits.length} 条`;
        case 'wechat-draft':
          return r.status === 'draft_pushed' ? '已写入草稿箱' : '未推送 · 仅 draft/add';
        case 'prompt-expand': {
          const x = cp('expand_prompt');
          return x ? `${(x.latency_ms / 1000).toFixed(2)}s` : r.status === 'completed' ? '已跳过' : '待执行';
        }
        case 'image-gen': {
          const x = cp('generate_images');
          return x ? `${(x.latency_ms / 1000).toFixed(2)}s` : 'ImageGenPort';
        }
        case 'seaweedfs-studio': {
          const imgs = (r.artifact_json as { images?: unknown[] } | null)?.images;
          return Array.isArray(imgs) && imgs.length > 0 ? `${imgs.length} 张已归档` : '待归档';
        }
        case 'xhs-plan': {
          const x = cp('plan_xhs_cards');
          return x ? `${(x.latency_ms / 1000).toFixed(2)}s` : '待策划';
        }
        case 'xhs-render': {
          const x = cp('generate_xhs_cards');
          return x ? `${(x.latency_ms / 1000).toFixed(2)}s` : '3:4 卡片';
        }
        case 'xhs-gallery': {
          const imgs = (r.artifact_json as { images?: unknown[] } | null)?.images;
          return Array.isArray(imgs) && imgs.length > 0 ? `${imgs.length} 页套图` : '待归档';
        }
        default:
          return '—';
      }
    },
    [trace, wsLive, isForkRun]
  );

  // Build React Flow nodes & edges
  const flowNodes = useMemo<Node[]>(() => {
    const laneCols = isStudioRun ? 3 : 4;
    const laneInnerW = laneCols * CARD_W + (laneCols - 1) * CARD_GAP_X + LANE_PAD_X * 2;
    const totalLaneW = LANE_RAIL_W + laneInnerW;
    const rowH = showAdr ? 256 : LANE_H;

    const lanesSource = isXhsRun
      ? XHS_CARD_LANES.map((l) => ({ id: l.tag, ...l }))
      : isImageRun
        ? IMAGE_BATCH_LANES.map((l) => ({ id: l.tag, ...l }))
        : LANES;
    const lanes: Node[] = lanesSource.map((lane, i) => ({
      id: `lane-${lane.id}`,
      type: 'laneNode',
      position: { x: 0, y: i * (rowH + LANE_GAP_Y) },
      draggable: false,
      selectable: false,
      zIndex: -1,
      data: {
        ...lane,
        width: totalLaneW,
        height: rowH,
      } satisfies LaneNodeData,
    }));

    const focusId = !isStudioRun && walkIdx !== null ? WALKTHROUGH_STEPS[walkIdx]?.nodeId : null;
    const cards: Node[] = activeNodesDef.map((def) => {
      const yBase = def.row * (rowH + LANE_GAP_Y) + LANE_PAD_Y;
      const x = LANE_RAIL_W + LANE_PAD_X + def.col * (CARD_W + CARD_GAP_X);
      const dimmed = focusId !== null && focusId !== def.id;
      return {
        id: def.id,
        type: 'archNode',
        position: { x, y: yBase },
        selected: selectedNodeId === def.id,
        data: {
          def,
          status: nodeStatuses[def.id],
          metric: nodeMetric(def.id),
          showAdr,
          dimmed,
          focused: focusId === def.id,
          fanout: !isStudioRun && def.id === 'decomposer' ? decomposerFanout : undefined,
          approvalInvalidated: !isStudioRun && def.id === 'ed25519' ? Boolean(approvalInvalidated) : false,
        } satisfies ArchNodeData,
      };
    });

    return [...lanes, ...cards];
  }, [nodeMetric, nodeStatuses, selectedNodeId, showAdr, walkIdx, decomposerFanout, approvalInvalidated, isImageRun, isXhsRun, isStudioRun, activeNodesDef]);

  const flowEdges = useMemo<Edge[]>(() => {
    const list: Edge[] = activeEdgesDef.map((e) => {
      const stFrom = nodeStatuses[e.from];
      const stTo = nodeStatuses[e.to];
      const isSkipped = stTo === 'skipped' || stFrom === 'skipped';
      const isBrokenLock = e.from === 'ed25519' && Boolean(approvalInvalidated);
      const isError = stTo === 'error' || isBrokenLock;
      const isActive = stTo === 'active' || stTo === 'wait';
      const isDone = !isSkipped && !isError && !isActive && stFrom === 'done' && stTo === 'done';

      const color = isError
        ? '#DC2626'
        : isActive
          ? '#2563EB'
          : isDone
            ? '#64748B'
            : isSkipped
              ? '#CBD5E1'
              : '#94A3B8';

      return {
        id: e.id,
        source: e.from,
        target: e.to,
        sourceHandle: e.sourceHandle ?? 'right',
        targetHandle: e.targetHandle ?? 'left',
        type: 'smoothstep',
        animated: animatePulse && !isSkipped && (isActive || isDone),
        label: isBrokenLock ? 'BLOCKED · hash 失配' : e.label,
        labelStyle: { fill: isError ? '#DC2626' : '#475569', fontSize: 10, fontWeight: 600, fontFamily: 'JetBrains Mono, monospace' },
        labelBgStyle: { fill: '#FFFFFF', fillOpacity: 0.94 },
        labelBgPadding: [6, 3] as [number, number],
        labelBgBorderRadius: 6,
        markerEnd: { type: MarkerType.ArrowClosed, color, width: 15, height: 15 },
        style: {
          stroke: color,
          strokeWidth: isActive || isError ? 2.1 : 1.5,
          strokeDasharray: isSkipped ? '4 4' : isError ? '5 4' : undefined,
        },
      };
    });

    // Zero-cost fork bypass edge (routes cleanly in swimlane gap)
    if (!isStudioRun && isForkRun) {
      list.push({
        id: 'fork-bypass',
        source: 'orchestrator',
        target: 'evidence',
        sourceHandle: 'bottom',
        targetHandle: 'top',
        type: 'smoothstep',
        zIndex: 12,
        animated: animatePulse,
        label: 'REUSED · 0 采集',
        labelStyle: { fill: '#15803D', fontSize: 10, fontWeight: 700, fontFamily: 'JetBrains Mono, monospace' },
        labelBgStyle: { fill: '#F0FDF4', fillOpacity: 0.98, stroke: '#86EFAC', strokeWidth: 1 },
        labelBgPadding: [7, 3] as [number, number],
        labelBgBorderRadius: 6,
        markerEnd: { type: MarkerType.ArrowClosed, color: '#16A34A', width: 16, height: 16 },
        style: { stroke: '#16A34A', strokeWidth: 2.2 },
      });
    }
    return list;
  }, [animatePulse, isForkRun, isStudioRun, activeEdgesDef, nodeStatuses, approvalInvalidated]);

  const selectedNode = useMemo(
    () => (selectedNodeId ? activeNodesDef.find((n) => n.id === selectedNodeId) ?? null : null),
    [selectedNodeId, activeNodesDef]
  );

  const searchResults = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return ARCH_NODES;
    return ARCH_NODES.filter(
      (n) =>
        n.name.toLowerCase().includes(q) ||
        n.endpoint.toLowerCase().includes(q) ||
        n.solution.toLowerCase().includes(q) ||
        n.solves.toLowerCase().includes(q) ||
        n.tech.some((t) => t.toLowerCase().includes(q))
    );
  }, [searchQuery]);

  const handleLaunch = async () => {
    if (!topicInput.trim() || busy) return;
    setBusy(true);
    setError(null);
    try {
      const payload =
        newRunKind === 'image_batch'
          ? {
              title: topicInput.trim(),
              workflow_kind: 'image_batch',
              input: {
                prompt: topicInput.trim(),
                count: imgCount,
                size: imgSize,
                style_hint: imgStyle.trim() || undefined,
                expand_prompt: imgExpand,
              },
            }
          : newRunKind === 'xhs_card'
            ? {
                title: topicInput.trim(),
                workflow_kind: 'xhs_card',
                input: {
                  topic: topicInput.trim(),
                  count: imgCount,
                  size: imgSize === '1024x576' ? '864x1152' : imgSize,
                  style_hint: imgStyle.trim() || undefined,
                },
              }
            : { title: topicInput.trim(), workflow_kind: 'intel_article', max_sources: 5 };
      const res = await fetch('/api/v1/runs', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setActiveRunId(data.run_id);
      setTopicInput('');
      setNewRunOpen(false);
      setNotice(
        newRunKind === 'image_batch'
          ? `已启动独立生图工作流（${imgCount} 张 · ${imgSize}）`
          : newRunKind === 'xhs_card'
            ? `已启动小红书图文套图工作流（${imgCount} 页）`
            : '已启动 4 服务真分布式采集分析任务'
      );
      await fetchOverview();
    } catch (e) {
      setError(e instanceof Error ? e.message : '启动失败');
    } finally {
      setBusy(false);
    }
  };

  const handleFork = async (note: string) => {
    if (!activeRunId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(activeRunId)}/fork`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ editorial_feedback: note }),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setActiveRunId(data.run_id);
      setNotice('已零采集成本创建分叉重写任务');
      await fetchOverview();
    } catch (e) {
      setError(e instanceof Error ? e.message : '分叉失败');
    } finally {
      setBusy(false);
    }
  };

  const handleRetryRun = async (runId?: string) => {
    const targetId = runId || activeRunId;
    if (!targetId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(targetId)}/retry`, {
        method: 'POST',
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setActiveRunId(data.run_id);
      setNotice(
        data.mode === 'resumed_from_bundle'
          ? '已从冻结证据包断点恢复重试（零采集成本）'
          : '已按原选题重新发起分布式采集与分析'
      );
      await fetchOverview();
    } catch (e) {
      setError(e instanceof Error ? e.message : '重试失败');
    } finally {
      setBusy(false);
    }
  };

  const handleSaveArticle = async (markdown: string) => {
    if (!activeRunId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(activeRunId)}/article`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ markdown }),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setNotice('已保存并重算 article_sha256（已追加审计链）');
      await fetchTrace(activeRunId);
      await fetchOverview();
    } catch (e) {
      setError(e instanceof Error ? e.message : '保存失败');
    } finally {
      setBusy(false);
    }
  };

  const handleReviseArticle = async (extraNote?: string) => {
    if (!activeRunId || busy) return null;
    setBusy(true);
    setError(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(activeRunId)}/revise`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ extra_note: extraNote || undefined }),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      const vLabel =
        data.verify && typeof data.verify.verdict === 'string'
          ? ` · 复核${data.verify.verdict === 'pass' ? '通过' : `仍建议修订（${data.verify.issue_count ?? 0} 项）`}`
          : '';
      setNotice(`已修订并重算哈希 ${String(data.new_sha256).slice(0, 8)}…${vLabel}`);
      await fetchTrace(activeRunId);
      await fetchOverview();
      return data;
    } catch (e) {
      setError(e instanceof Error ? e.message : '修订失败');
      return null;
    } finally {
      setBusy(false);
    }
  };

  const handlePatchBlock = async (blockIndex: number, instruction: string, excerpt?: string): Promise<boolean> => {
    if (!activeRunId || busy || chatBusy) return false;
    const isImgReq =
      !/(删|去掉|移除|不要图|不用图)/.test(instruction) &&
      /(配图|插图|示意图|概念图|流程图|架构图|一张图|个图|张图|图片|图解)/.test(instruction) &&
      /(加|增|添|插|配一|配张|配个|画|生|补|来|做|放)/.test(instruction);
    const tempUid = `u_blk_${Date.now()}`;
    const tempAid = `a_blk_${Date.now()}`;
    const shortEx = (excerpt ?? '').replace(/\s+/g, ' ').trim().slice(0, 22);
    const userLabel = shortEx
      ? `第 ${blockIndex + 1} 段（「${shortEx}…」）：${instruction}`
      : `第 ${blockIndex + 1} 段：${instruction}`;
    setChatMsgs((prev) => [
      ...prev,
      { id: tempUid, role: 'user', content: userLabel },
      {
        id: tempAid,
        role: 'assistant',
        content: '',
        steps: [
          isImgReq
            ? `正在为第 ${blockIndex + 1} 段生成配图（通常需要 20~40 秒）…`
            : `正在精准改写第 ${blockIndex + 1} 段…`,
        ],
      },
    ]);
    setPatchingBlock({ index: blockIndex, isImage: isImgReq });
    setChatBusy(true);
    setError(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(activeRunId)}/article/patch-block`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ block_index: blockIndex, instruction, record_in_chat: true }),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setRevisionCount(Number(data.revision_count ?? revisionCount + 1));
      setNotice(data.summary || `已精准修改第 ${blockIndex + 1} 段`);
      await Promise.all([fetchTrace(activeRunId), fetchRunMessages(activeRunId), fetchOverview()]);
      return true;
    } catch (e) {
      const errMsg = e instanceof Error ? e.message : '局部修改失败';
      setChatMsgs((prev) =>
        prev.map((m) => (m.id === tempAid ? { ...m, content: `没能完成这次修改：${errMsg}` } : m))
      );
      setError(errMsg);
      return false;
    } finally {
      setPatchingBlock(null);
      setChatBusy(false);
    }
  };

  const handleUndoArticle = async () => {
    if (!activeRunId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(activeRunId)}/article/undo`, {
        method: 'POST',
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setRevisionCount(Number(data.remaining_revisions ?? 0));
      setNotice(data.summary || '已撤回至上一版本');
      await Promise.all([fetchTrace(activeRunId), fetchOverview()]);
    } catch (e) {
      setError(e instanceof Error ? e.message : '撤回失败');
    } finally {
      setBusy(false);
    }
  };

  const handleRegenCover = async (customPrompt?: string) => {
    if (!activeRunId || regenBusyKey) return;
    setRegenBusyKey('cover');
    setError(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(activeRunId)}/cover`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ prompt: customPrompt?.trim() || undefined }),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setCoverRev((v) => v + 1);
      setNotice('已重新生成封面图');
      await fetchTrace(activeRunId);
    } catch (e) {
      setError(e instanceof Error ? e.message : '重画封面失败');
    } finally {
      setRegenBusyKey(null);
    }
  };

  const handleRegenIllustration = async (imageId: string, customPrompt?: string) => {
    if (!activeRunId || regenBusyKey) return;
    setRegenBusyKey(`ill-${imageId}`);
    setError(null);
    try {
      const res = await fetch(
        `/api/v1/runs/${encodeURIComponent(activeRunId)}/illustrations/${encodeURIComponent(imageId)}/regenerate`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ prompt: customPrompt?.trim() || undefined }),
        }
      );
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setNotice('已原地重画这张正文配图（可一键撤回）');
      await Promise.all([fetchTrace(activeRunId), fetchRunRevisions(activeRunId)]);
    } catch (e) {
      setError(e instanceof Error ? e.message : '重画配图失败');
    } finally {
      setRegenBusyKey(null);
    }
  };

  const handleRegenStudioImage = async (imageId: string, customPrompt?: string) => {
    if (!activeRunId || regenBusyKey) return;
    setRegenBusyKey(`studio-${imageId}`);
    setError(null);
    try {
      const res = await fetch(
        `/api/v1/runs/${encodeURIComponent(activeRunId)}/studio-images/${encodeURIComponent(imageId)}/regenerate`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ prompt: customPrompt?.trim() || undefined }),
        }
      );
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setNotice('已原地重画这张图片，其余图片保持不变');
      await fetchTrace(activeRunId);
    } catch (e) {
      setError(e instanceof Error ? e.message : '重画图片失败');
    } finally {
      setRegenBusyKey(null);
    }
  };

  const handleFillStudioSlot = async (index: number, caption?: string, prompt?: string) => {
    if (!activeRunId || regenBusyKey) return;
    setRegenBusyKey(`fill-${index}`);
    setError(null);
    try {
      const res = await fetch(
        `/api/v1/runs/${encodeURIComponent(activeRunId)}/studio-images/fill-slot`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ index, caption, prompt }),
        }
      );
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setNotice(`已补画完成第 ${index} 张图片`);
      await Promise.all([fetchTrace(activeRunId), fetchOverview()]);
    } catch (e) {
      setError(e instanceof Error ? e.message : `补画第 ${index} 张失败`);
    } finally {
      setRegenBusyKey(null);
    }
  };

  const handleDeriveXhsCards = async (sourceRunId: string, articleTitle: string) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await fetch('/api/v1/runs', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          title: articleTitle,
          workflow_kind: 'xhs_card',
          input: {
            topic: articleTitle,
            source_run_id: sourceRunId,
            count: 3,
            size: '864x1152',
          },
        }),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      const newId = String(data.run_id);
      clearedForNewChatRef.current = false;
      activeRunIdRef.current = newId;
      setTrace(null);
      setRevisionCount(0);
      setActiveRunId(newId);
      setNotice('已基于这篇定稿长文开始制作 3 张小红书套图');
      await fetchOverview();
    } catch (e) {
      setError(e instanceof Error ? e.message : '发起小红书派生失败');
    } finally {
      setBusy(false);
    }
  };

  const handleCancelRun = async (runId?: string) => {
    const targetId = runId || activeRunId;
    if (!targetId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(targetId)}/cancel`, {
        method: 'POST',
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setNotice(data.message || '已停止当前任务');
      await fetchTrace(targetId);
      await fetchOverview();
    } catch (e) {
      setError(e instanceof Error ? e.message : '停止任务失败');
    } finally {
      setBusy(false);
    }
  };

  const handleApprove = async (approved: boolean): Promise<boolean> => {
    if (!activeRunId || busy) return false;
    setBusy(true);
    setError(null);
    setWechatPushError(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(activeRunId)}/approval`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          approver_user_id: 'editor_admin',
          approved,
          comment: approved ? '人工签发 Ed25519 写入草稿箱' : '退回修订',
        }),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setNotice(approved ? `已存入微信草稿箱：${data.draft_id}` : `已退回并记录：${data.audit_entry_hash?.slice(0, 12)}…`);
      await fetchTrace(activeRunId);
      await fetchOverview();
      return true;
    } catch (e) {
      const msg = e instanceof Error ? e.message : '审批失败';
      if (approved && viewMode === 'chat') {
        setWechatPushError(msg);
      } else {
        setError(msg);
      }
      return false;
    } finally {
      setBusy(false);
    }
  };

  const handleChat = async (preset?: string) => {
    const text = (preset ?? chatInput).trim();
    if (!text || chatBusy) return;
    const aid = `a_${Date.now()}`;
    let currentRunId = activeRunId;
    const hist = chatMsgs.slice(-8).map((m) => ({ role: m.role, content: m.content }));
    setChatMsgs((p) => [...p, { id: `u_${Date.now()}`, role: 'user', content: text }, { id: aid, role: 'assistant', content: '' }]);
    setChatInput('');
    setChatBusy(true);
    try {
      const res = await fetch('/api/v1/assistant/chat', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream' },
        body: JSON.stringify({
          run_id: activeRunId,
          message: text,
          history: hist,
          search_web: chatSearch,
          execute_tools: chatExecTools,
        }),
      });
      if (!res.ok || !res.body) throw new Error(`HTTP ${res.status}`);
      const reader = res.body.getReader();
      const dec = new TextDecoder();
      let buf = '';
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        buf += dec.decode(value, { stream: true });
        const parts = buf.split('\n\n');
        buf = parts.pop() || '';
        for (const p of parts) {
          let ev = 'message';
          let data = '';
          for (const l of p.split('\n')) {
            if (l.startsWith('event:')) ev = l.slice(6).trim();
            if (l.startsWith('data:')) data = l.slice(5).trim();
          }
          if (!data) continue;
          const obj = JSON.parse(data);
          if (ev === 'plan' && Array.isArray(obj.steps)) {
            setChatMsgs((prev) => prev.map((m) => (m.id === aid ? { ...m, plan: obj.steps } : m)));
          }
          if (ev === 'step' && obj.thought) {
            setChatMsgs((prev) =>
              prev.map((m) =>
                m.id === aid ? { ...m, steps: [...(m.steps ?? []), `第${obj.step}步：${obj.thought}`] } : m
              )
            );
          }
          if (ev === 'tool') {
            setChatMsgs((prev) =>
              prev.map((m) =>
                m.id === aid
                  ? {
                      ...m,
                      tools: [
                        ...(m.tools ?? []),
                        { tool: obj.tool, ok: Boolean(obj.ok), summary: obj.summary || '', diff: obj.diff || undefined },
                      ],
                    }
                  : m
              )
            );
            if (obj.ok && obj.result?.run_id && ['intel_start_article', 'intel_start_image_batch', 'intel_start_xhs_card', 'intel_fork_run', 'intel_retry_run'].includes(obj.tool)) {
              clearedForNewChatRef.current = false;
              const newId = String(obj.result.run_id);
              currentRunId = newId;
              activeRunIdRef.current = newId;
              skipMsgHydrateRunRef.current = newId;
              setTrace(null);
              setRevisionCount(0);
              setActiveRunId(newId);
            }
            if (obj.ok && obj.tool === 'intel_generate_cover') {
              setCoverRev((v) => v + 1);
            }
            if (obj.ok) {
              void fetchOverview();
              if (currentRunId) {
                void fetchTrace(currentRunId);
                void fetchRunRevisions(currentRunId);
              }
            }
          }
          if (ev === 'approval_link') {
            setChatMsgs((prev) =>
              prev.map((m) =>
                m.id === aid ? { ...m, approvalRunId: obj.run_id ? String(obj.run_id) : activeRunId || 'current' } : m
              )
            );
          }
          if (ev === 'delta' && obj.delta) setChatMsgs((prev) => prev.map((m) => (m.id === aid ? { ...m, content: m.content + obj.delta } : m)));
          if (ev === 'done') setChatMsgs((prev) => prev.map((m) => (m.id === aid ? { ...m, meta: `$${Number(obj.cost_usd || 0).toFixed(4)}${obj.tools_executed ? ` · ${obj.tools_executed} 操作` : ''}` } : m)));
          if (ev === 'error') setChatMsgs((prev) => prev.map((m) => (m.id === aid ? { ...m, content: `错误：${obj.error}` } : m)));
        }
      }
    } catch (e) {
      setChatMsgs((prev) => prev.map((m) => (m.id === aid ? { ...m, content: `请求失败：${e instanceof Error ? e.message : ''}` } : m)));
    } finally {
      setChatBusy(false);
    }
  };

  const sharedOverlays = (
    <>
      {error && <div className="toast error">{error}</div>}
      {notice && <div className="toast ok">{notice}</div>}
      {settingsOpen && (
        <SettingsDrawer
          onClose={() => setSettingsOpen(false)}
          onOpenSystemView={() => {
            setSettingsOpen(false);
            setViewMode('system');
          }}
          onUpdated={() => {
            void fetchOverview();
            if (activeRunId) void fetchTrace(activeRunId);
          }}
        />
      )}
      {authModalOpen && (
        <div className="modal-backdrop">
          <div className="newrun-modal" onClick={(e) => e.stopPropagation()}>
            <div className="diff-head">
              <h2>访问令牌验证（GATEWAY_API_TOKEN）</h2>
            </div>
            <p className="insp-p-sm">当前网关已启用访问令牌保护，请输入令牌以继续访问（仅存本机浏览器 localStorage）。</p>
            <input
              autoFocus
              type="password"
              className="insp-input"
              value={authTokenInput}
              onChange={(e) => setAuthTokenInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && authTokenInput.trim()) {
                  setGatewayToken(authTokenInput);
                  setAuthModalOpen(false);
                  void fetchOverview();
                }
              }}
              placeholder="粘贴 GATEWAY_API_TOKEN"
            />
            <div className="insp-btn-row" style={{ justifyContent: 'flex-end' }}>
              <button
                type="button"
                className="btn-blue"
                disabled={!authTokenInput.trim()}
                onClick={() => {
                  setGatewayToken(authTokenInput);
                  setAuthModalOpen(false);
                  void fetchOverview();
                }}
              >
                保存并连接
              </button>
            </div>
          </div>
        </div>
      )}
    </>
  );

  if (viewMode === 'chat') {
    return (
      <>
        <ChatWorkbench
          runs={runs}
          activeRunId={activeRunId}
          trace={trace}
          chatMsgs={chatMsgs.map((m) => ({
            id: m.id,
            role: m.role,
            content: m.content,
            steps: m.steps,
            actions: m.tools?.map((t) => ({ tool: t.tool, ok: t.ok, summary: t.summary })),
            showSendDraft: Boolean(m.approvalRunId),
            approvalRunId: m.approvalRunId,
          }))}
          chatBusy={chatBusy}
          patchingBlock={patchingBlock}
          actionBusy={busy}
          revisionCount={revisionCount}
          regenBusyKey={regenBusyKey}
          coverRev={coverRev}
          wechatPushError={wechatPushError}
          onClearWechatError={() => setWechatPushError(null)}
          onSelectRun={(id) => {
            clearedForNewChatRef.current = false;
            setWechatPushError(null);
            setActiveRunId(id);
          }}
          onNewChat={() => {
            clearedForNewChatRef.current = true;
            setWechatPushError(null);
            setChatMsgs([]);
            setActiveRunId(null);
            setTrace(null);
            setRevisionCount(0);
          }}
          onSend={(text) => void handleChat(text)}
          onPatchBlock={handlePatchBlock}
          onUndoArticle={() => void handleUndoArticle()}
          onRegenCover={(prompt) => void handleRegenCover(prompt)}
          onRegenIllustration={(imageId, prompt) => void handleRegenIllustration(imageId, prompt)}
          onRegenStudioImage={(imageId, prompt) => void handleRegenStudioImage(imageId, prompt)}
          onFillStudioSlot={(index, caption, prompt) => void handleFillStudioSlot(index, caption, prompt)}
          onDeriveXhsCards={(sourceRunId, title) => void handleDeriveXhsCards(sourceRunId, title)}
          onApproveDraft={() => handleApprove(true)}
          onCancel={(rid) => void handleCancelRun(rid)}
          onRetry={(rid) => void handleRetryRun(rid)}
          onOpenSettings={() => setSettingsOpen(true)}
          onNotice={setNotice}
        />
        {sharedOverlays}
      </>
    );
  }

  return (
    <div className="atlas-shell">
      {/* Clean Light Topbar matching 01-运行轨迹.webp */}
      <header className="atlas-topbar">
        <div className="brand-group">
          <button
            type="button"
            className="tool-btn"
            style={{ marginRight: 6 }}
            onClick={() => setViewMode('chat')}
          >
            ← 返回对话
          </button>
          <div className="brand-mark">
            <Sparkles size={16} color="#FFFFFF" />
          </div>
          <div className="brand-text">
            <strong>云说情报</strong>
            <span>活体架构运行图</span>
          </div>
          <span className="brand-crumb">/ 架构 / {lens === 'trace' ? '运行轨迹' : lens === 'deployment' ? '部署拓扑' : '代码边界'}</span>
        </div>

        <nav className="lens-switch" role="tablist" aria-label="视角切换">
          {(
            [
              ['trace', '运行轨迹', Activity],
              ['deployment', '部署拓扑', Network],
              ['crates', '代码边界', Layers],
            ] as const
          ).map(([id, label, Icon]) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={lens === id}
              className={`lens-btn ${lens === id ? 'active' : ''}`}
              onClick={() => setLens(id)}
            >
              <Icon size={14} />
              <span>{label}</span>
            </button>
          ))}
        </nav>

        <div className="top-actions">
          <div className="infra-dots">
            <span className={`infra-pill ${health?.postgres_connected ? 'ok' : ''}`}>
              <i /> PG18
            </span>
            <span className={`infra-pill ${trace?.nats?.available ? 'ok' : ''}`}>
              <i /> NATS
            </span>
            <span className={`infra-pill ${(trace?.counts.snapshots ?? 0) > 0 ? 'ok' : ''}`}>
              <i /> S3
            </span>
          </div>
          <button type="button" className="icon-btn" title="模型与凭据设置" onClick={() => setSettingsOpen(true)}>
            <Settings size={16} />
          </button>
          <button type="button" className="icon-btn" title="云说助手" onClick={() => setAsstOpen(true)}>
            <MessageSquareText size={16} />
          </button>
          <button type="button" className="btn-dark" onClick={() => setNewRunOpen(true)}>
            <Plus size={14} /> 新选题
          </button>
        </div>
      </header>

      {/* Secondary Context Strip */}
      <div className="atlas-subbar">
        <div className="subbar-left">
          <span className="live-label">
            <i className={`live-dot ${wsLive ? 'on' : ''}`} />
            {trace ? `${trace.run.status}` : '待载入任务'}
          </span>
          <span className="sub-sep">·</span>
          <span className="sub-stat">{isXhsRun ? 'xhs_card · 5 节点' : isImageRun ? 'image_batch · 5 节点' : '12 节点 · 11 条链路'}</span>
          {runs.length > 0 && (
            <select
              className="run-select"
              value={activeRunId ?? ''}
              onChange={(e) => setActiveRunId(e.target.value)}
              aria-label="选择运行任务"
            >
              {runs.map((r) => {
                const isImg = r.workflow_kind === 'image_batch';
                const isXhs = r.workflow_kind === 'xhs_card';
                const isFork = r.checkpoints?.some((c) => c.node_name === 'fork_from_bundle');
                const tag = isXhs ? '[小红书] ' : isImg ? '[生图] ' : isFork ? '[分叉] ' : '[主运行] ';
                return (
                  <option key={r.id} value={r.id}>
                    {tag}
                    {r.id.slice(0, 8)} · {r.objective.slice(0, 22)}
                  </option>
                );
              })}
            </select>
          )}
        </div>

        <div className="subbar-right">
          <button type="button" className="tool-search" onClick={() => setSearchOpen(true)}>
            <Search size={13} />
            <span>搜索节点 / 端口…</span>
            <kbd>⌘K</kbd>
          </button>
          <button type="button" className={`tool-btn ${showAdr ? 'active' : ''}`} onClick={() => setShowAdr((v) => !v)}>
            显示 ADR
          </button>
          <button type="button" className="tool-btn" onClick={() => setDiffOpen(true)}>
            <GitCompare size={13} /> 分叉对比
          </button>
          <button type="button" className={`tool-btn ${walkIdx !== null ? 'active' : ''}`} onClick={() => setWalkIdx(walkIdx === null ? 0 : null)}>
            <Compass size={13} /> 导览
          </button>
          <button type="button" className={`tool-btn ${animatePulse ? 'active' : ''}`} onClick={() => setAnimatePulse((v) => !v)}>
            {animatePulse ? <Pause size={13} /> : <Play size={13} />} 动画脉冲
          </button>
        </div>
      </div>

      {trace && (trace.run.status === 'interrupted' || trace.run.status === 'failed') && (
        <div className="retry-strip">
          <span className="retry-strip-msg">
            <strong>{trace.run.status === 'interrupted' ? '任务已中断' : '任务执行失败'}</strong>
            {trace.run.error ? ` · ${trace.run.error}` : ''}
          </span>
          <button
            type="button"
            className="btn-blue"
            style={{ height: 28, fontSize: 12, padding: '0 12px' }}
            disabled={busy}
            onClick={() => void handleRetryRun(trace.run.id)}
          >
            {busy ? '重试中…' : trace.run.evidence_bundle ? '从证据包一键重试' : '一键重新发起'}
          </button>
        </div>
      )}

      {error && <div className="toast error">{error}</div>}
      {notice && <div className="toast ok">{notice}</div>}

      {/* Main Workspace */}
      <div className="atlas-main">
        <div className="atlas-canvas-col">
          {lens === 'trace' && (
            <>
              {/* Mobile view toggle (390px) */}
              <div className="mobile-view-toggle">
                <button type="button" className={mobileMode === 'list' ? 'active' : ''} onClick={() => setMobileMode('list')}>纵向流程</button>
                <button type="button" className={mobileMode === 'canvas' ? 'active' : ''} onClick={() => setMobileMode('canvas')}>画布拓扑</button>
              </div>

              {/* Desktop / optional Mobile Canvas */}
              <div className={`rf-canvas-wrap ${mobileMode === 'list' ? 'mobile-hide' : ''}`}>
                <ReactFlowProvider>
                  <FlowCanvasInner
                    nodes={flowNodes}
                    edges={flowEdges}
                    onSelectNode={(id) => setSelectedNodeId(id)}
                    focusRequest={focusRequest}
                  />
                </ReactFlowProvider>

                {/* Guided Walkthrough Overlay */}
                {walkIdx !== null && (
                  <div className="walk-card">
                    <div className="walk-head">
                      <span>导览 {walkIdx + 1} / {WALKTHROUGH_STEPS.length}</span>
                      <strong>{WALKTHROUGH_STEPS[walkIdx].title}</strong>
                      <button type="button" className="icon-btn" onClick={() => setWalkIdx(null)} aria-label="退出导览">
                        <X size={14} />
                      </button>
                    </div>
                    <p>{WALKTHROUGH_STEPS[walkIdx].note}</p>
                    <div className="walk-foot">
                      <button type="button" className="tool-btn" onClick={() => setWalkIdx((walkIdx - 1 + WALKTHROUGH_STEPS.length) % WALKTHROUGH_STEPS.length)}>
                        <ChevronLeft size={14} /> 上一步
                      </button>
                      <button type="button" className="btn-blue" onClick={() => setWalkIdx((walkIdx + 1) % WALKTHROUGH_STEPS.length)}>
                        下一步 <ChevronRight size={14} />
                      </button>
                    </div>
                  </div>
                )}
              </div>

              {/* Mobile Vertical Pipeline List (390px) */}
              <div className={`mobile-list ${mobileMode === 'canvas' ? 'mobile-hide' : ''}`}>
                {LANES.map((lane) => (
                  <div key={lane.id} className="m-lane">
                    <div className="m-lane-head" style={{ backgroundColor: lane.bg, borderColor: lane.border }}>
                      <span style={{ backgroundColor: lane.badgeBg, color: lane.badgeInk }}>{lane.tag}</span>
                      <strong>{lane.title}</strong>
                    </div>
                    {ARCH_NODES.filter((n) => n.lane === lane.id).map((n) => {
                      const st = nodeStatuses[n.id];
                      return (
                        <button
                          key={n.id}
                          type="button"
                          className={`m-card status-${st}`}
                          onClick={() => setSelectedNodeId(n.id)}
                        >
                          <div className="insp-row-between">
                            <strong>{n.name}</strong>
                            <span className={`rf-status-pill status-${st}`}>{st}</span>
                          </div>
                          <div className="m-sol">{n.solution}</div>
                          <div className="m-metric tabular">{nodeMetric(n.id)}</div>
                        </button>
                      );
                    })}
                  </div>
                ))}
              </div>

              <TimelineWaterfall
                checkpoints={trace?.checkpoints ?? []}
                onFocusNode={(nodeId) => {
                  setSelectedNodeId(nodeId);
                  setFocusRequest({ id: nodeId, tick: Date.now() });
                }}
              />
            </>
          )}

          {lens === 'deployment' && (
            <DeploymentView
              health={health}
              trace={trace}
              onInspectNode={(id) => setSelectedNodeId(id)}
            />
          )}

          {lens === 'crates' && (
            <CodeBoundaryView
              manifest={manifest}
              highlightCrate={highlightCrate}
              onSelectCrate={setHighlightCrate}
            />
          )}
        </div>

        {isStudioRun && trace && lens !== 'crates' ? (
          <StudioImagePanel
            trace={trace}
            busy={busy}
            onRetry={(rid) => void handleRetryRun(rid)}
            onNotice={setNotice}
          />
        ) : selectedNode && lens !== 'crates' && (
          <NodeInspector
            node={selectedNode}
            status={nodeStatuses[selectedNode.id]}
            trace={trace}
            events={events}
            wsLive={wsLive}
            busy={busy}
            onClose={() => setSelectedNodeId(null)}
            onSelectNode={(id) => {
              setSelectedNodeId(id);
              setFocusRequest({ id, tick: Date.now() });
            }}
            onJumpCrates={(crateName) => {
              setHighlightCrate(crateName);
              setLens('crates');
            }}
            onApprove={(ok) => void handleApprove(ok)}
            onFork={(note) => void handleFork(note)}
            onRetry={(rid) => void handleRetryRun(rid)}
            onSaveArticle={handleSaveArticle}
            onRevise={handleReviseArticle}
            onRefresh={async () => {
              if (activeRunId) {
                await fetchTrace(activeRunId);
                await fetchOverview();
              }
            }}
            onOpenDiff={() => setDiffOpen(true)}
            onNotice={setNotice}
            approvalInvalidated={approvalInvalidated}
          />
        )}
      </div>

      {/* Node Search Modal (⌘K) */}
      {searchOpen && (
        <div className="modal-backdrop" onClick={() => setSearchOpen(false)}>
          <div className="cmd-modal" onClick={(e) => e.stopPropagation()}>
            <div className="cmd-input-row">
              <Search size={16} />
              <input
                autoFocus
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder="输入节点名、端口、技术栈或解决的问题…"
              />
              <button type="button" className="icon-btn" onClick={() => setSearchOpen(false)}><X size={16} /></button>
            </div>
            <div className="cmd-list">
              {searchResults.map((n) => (
                <button
                  key={n.id}
                  type="button"
                  className="cmd-item"
                  onClick={() => {
                    setLens('trace');
                    setSelectedNodeId(n.id);
                    setFocusRequest({ id: n.id, tick: Date.now() });
                    setSearchOpen(false);
                    setSearchQuery('');
                  }}
                >
                  <div>
                    <strong>{n.name}</strong>
                    <span>{n.solution}</span>
                  </div>
                  <code>{n.endpoint}</code>
                </button>
              ))}
            </div>
          </div>
        </div>
      )}

      {/* New Run Modal */}
      {newRunOpen && (
        <div className="modal-backdrop" onClick={() => setNewRunOpen(false)}>
          <div className="newrun-modal" onClick={(e) => e.stopPropagation()}>
            <div className="diff-head">
              <h2>发起新任务（可插拔工作流）</h2>
              <button type="button" className="icon-btn" onClick={() => setNewRunOpen(false)}><X size={18} /></button>
            </div>
            <div style={{ display: 'flex', gap: 6, marginBottom: 4 }}>
              <button
                type="button"
                className={`tool-btn ${newRunKind === 'intel_article' ? 'active' : ''}`}
                onClick={() => setNewRunKind('intel_article')}
              >
                情报文章（intel_article）
              </button>
              <button
                type="button"
                className={`tool-btn ${newRunKind === 'image_batch' ? 'active' : ''}`}
                onClick={() => setNewRunKind('image_batch')}
              >
                独立生图
              </button>
              <button
                type="button"
                className={`tool-btn ${newRunKind === 'xhs_card' ? 'active' : ''}`}
                onClick={() => setNewRunKind('xhs_card')}
              >
                小红书套图
              </button>
            </div>
            <input
              autoFocus
              className="insp-input"
              value={topicInput}
              onChange={(e) => setTopicInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') void handleLaunch();
              }}
              placeholder={
                newRunKind === 'image_batch'
                  ? '描述画面主题，例如：晨雾中的极简木质书房，自然光透进百叶窗'
                  : newRunKind === 'xhs_card'
                    ? '输入小红书笔记主题，例如：Rust 入门最容易踩的 3 个坑'
                    : '例如：2026 Rust AI 智能体可靠性与成本架构趋势'
              }
            />
            {(newRunKind === 'image_batch' || newRunKind === 'xhs_card') && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8, fontSize: 12 }}>
                <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
                  <label style={{ display: 'flex', alignItems: 'center', gap: 5 }}>
                    张数
                    <select className="run-select" value={imgCount} onChange={(e) => setImgCount(Number(e.target.value))}>
                      {[1, 2, 3, 4].map((n) => (
                        <option key={n} value={n}>{n} 张</option>
                      ))}
                    </select>
                  </label>
                  <label style={{ display: 'flex', alignItems: 'center', gap: 5 }}>
                    尺寸
                    <select className="run-select" value={imgSize} onChange={(e) => setImgSize(e.target.value)}>
                      <option value="1024x576">1024×576 (16:9)</option>
                      <option value="1024x1024">1024×1024 (1:1)</option>
                      <option value="900x383">900×383 (公众号封面)</option>
                      <option value="576x1024">576×1024 (9:16)</option>
                    </select>
                  </label>
                  <label style={{ display: 'flex', alignItems: 'center', gap: 5, cursor: 'pointer' }}>
                    <input type="checkbox" checked={imgExpand} onChange={(e) => setImgExpand(e.target.checked)} />
                    AI 扩写提示词
                  </label>
                </div>
                <input
                  className="insp-input"
                  value={imgStyle}
                  onChange={(e) => setImgStyle(e.target.value)}
                  placeholder="可选风格偏好（如：胶片质感 / 瑞士极简插画 / 等距轴测）"
                />
              </div>
            )}
            <div className="insp-btn-row" style={{ justifyContent: 'flex-end' }}>
              <button type="button" className="tool-btn" onClick={() => setNewRunOpen(false)}>取消</button>
              <button type="button" className="btn-blue" disabled={busy || !topicInput.trim()} onClick={() => void handleLaunch()}>
                {busy ? '启动中…' : newRunKind === 'image_batch' ? '启动生图工作流' : newRunKind === 'xhs_card' ? '启动小红书套图' : '启动分布式任务'}
              </button>
            </div>
          </div>
        </div>
      )}

      {diffOpen && (
        <ForkDiffModal runs={runs} initialA={activeRunId} onClose={() => setDiffOpen(false)} />
      )}

      {settingsOpen && (
        <SettingsDrawer
          onClose={() => setSettingsOpen(false)}
          onOpenSystemView={() => {
            setSettingsOpen(false);
            setViewMode('system');
          }}
          onUpdated={() => {
            void fetchOverview();
            if (activeRunId) void fetchTrace(activeRunId);
          }}
        />
      )}

      {/* Gateway Token Login Modal (shown automatically only when backend returns 401) */}
      {authModalOpen && (
        <div className="modal-backdrop">
          <div className="newrun-modal" onClick={(e) => e.stopPropagation()}>
            <div className="diff-head">
              <h2>访问令牌验证（GATEWAY_API_TOKEN）</h2>
            </div>
            <p className="insp-p-sm">当前网关已启用访问令牌保护，请输入令牌以继续访问 API、SSE 与 WebSocket（仅存本机浏览器 localStorage）。</p>
            <input
              autoFocus
              type="password"
              className="insp-input"
              value={authTokenInput}
              onChange={(e) => setAuthTokenInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && authTokenInput.trim()) {
                  setGatewayToken(authTokenInput);
                  setAuthModalOpen(false);
                  void fetchOverview();
                }
              }}
              placeholder="粘贴 GATEWAY_API_TOKEN"
            />
            <div className="insp-btn-row" style={{ justifyContent: 'flex-end' }}>
              <button
                type="button"
                className="btn-blue"
                disabled={!authTokenInput.trim()}
                onClick={() => {
                  setGatewayToken(authTokenInput);
                  setAuthModalOpen(false);
                  void fetchOverview();
                }}
              >
                保存并连接
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Assistant Drawer */}
      {asstOpen && (
        <div className="modal-backdrop right" onClick={() => setAsstOpen(false)}>
          <aside className="asst-drawer" onClick={(e) => e.stopPropagation()}>
            <div className="diff-head">
              <div>
                <h2>云说助手</h2>
                <span>连接 PG18 冻结证据包，流式直答</span>
              </div>
              <button type="button" className="icon-btn" onClick={() => setAsstOpen(false)}><X size={18} /></button>
            </div>
            {chatMsgs.length === 0 && (
              <div className="asst-chips">
                {QUICK_PROMPTS.map((q) => (
                  <button key={q} type="button" className="asst-chip" onClick={() => void handleChat(q)}>{q}</button>
                ))}
              </div>
            )}
            <div className="asst-msgs">
              {chatMsgs.map((m) => (
                <div key={m.id} className={`asst-msg ${m.role}`}>
                  {m.plan && m.plan.length > 0 && (
                    <div style={{ fontSize: 11, marginBottom: 6, padding: '5px 8px', borderRadius: 6, background: '#EFF6FF', border: '1px solid #BFDBFE', color: '#1E3A8A' }}>
                      <strong>执行计划：</strong>
                      {m.plan.join(' → ')}
                    </div>
                  )}
                  {m.steps && m.steps.length > 0 && (
                    <div style={{ fontSize: 10.5, color: '#64748B', marginBottom: 4, display: 'flex', flexDirection: 'column', gap: 2 }}>
                      {m.steps.map((s, i) => (
                        <div key={i}>▸ {s}</div>
                      ))}
                    </div>
                  )}
                  {m.tools && m.tools.length > 0 && (
                    <div style={{ display: 'flex', flexDirection: 'column', gap: 4, marginBottom: 6 }}>
                      {m.tools.map((t, i) => (
                        <div
                          key={`${t.tool}-${i}`}
                          style={{
                            fontSize: 11,
                            padding: '4px 8px',
                            borderRadius: 6,
                            background: t.ok ? '#F0FDF4' : '#FEF2F2',
                            border: `1px solid ${t.ok ? '#BBF7D0' : '#FECACA'}`,
                            color: t.ok ? '#166534' : '#B91C1C',
                          }}
                        >
                          <div><strong>{t.ok ? '✓' : '✗'} {t.tool}</strong> · {t.summary}</div>
                          {t.diff && <code style={{ fontSize: 10, display: 'block', marginTop: 2, opacity: 0.9 }}>变更：{t.diff}</code>}
                        </div>
                      ))}
                    </div>
                  )}
                  <div>{m.content || (chatBusy && m.role === 'assistant' ? '思考与执行中…' : '')}</div>
                  {m.approvalRunId && (
                    <button
                      type="button"
                      className="btn-blue"
                      style={{ marginTop: 8, height: 30, fontSize: 12 }}
                      onClick={() => {
                        if (m.approvalRunId && m.approvalRunId !== 'current') {
                          setActiveRunId(m.approvalRunId);
                        }
                        setLens('trace');
                        setSelectedNodeId('ed25519');
                        setFocusRequest({ id: 'ed25519', tick: Date.now() });
                        setAsstOpen(false);
                      }}
                    >
                      打开 Ed25519 审批闸门 →
                    </button>
                  )}
                  {m.meta && <div className="asst-meta tabular">{m.meta}</div>}
                </div>
              ))}
            </div>
            <div className="asst-composer">
              <textarea
                value={chatInput}
                onChange={(e) => setChatInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey) {
                    e.preventDefault();
                    void handleChat();
                  }
                }}
                placeholder="问证据、拟标题、查逻辑薄弱点…"
              />
              <div className="insp-row-between">
                <div style={{ display: 'flex', gap: 12 }}>
                  <label className="asst-check">
                    <input type="checkbox" checked={chatExecTools} onChange={(e) => setChatExecTools(e.target.checked)} />
                    允许执行操作
                  </label>
                  <label className="asst-check">
                    <input type="checkbox" checked={chatSearch} onChange={(e) => setChatSearch(e.target.checked)} />
                    联网追查
                  </label>
                </div>
                <button type="button" className="btn-blue" disabled={chatBusy || !chatInput.trim()} onClick={() => void handleChat()}>发送</button>
              </div>
            </div>
          </aside>
        </div>
      )}
    </div>
  );
}
