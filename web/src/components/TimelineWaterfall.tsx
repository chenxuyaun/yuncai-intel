import { useEffect, useMemo, useRef, useState } from 'react';
import * as echarts from 'echarts';
import { ChevronDown, ChevronUp, Clock } from 'lucide-react';
import type { TraceCheckpoint } from '../types';

const STAGE_COLOR: Record<string, string> = {
  collect: '#0D9488',
  decompose_and_verify: '#2563EB',
  draft_and_review: '#7C3AED',
  fork_from_bundle: '#16A34A',
};

const STAGE_LABEL: Record<string, string> = {
  collect: '采集',
  decompose_and_verify: '解构核验',
  draft_and_review: '流式成稿',
  fork_from_bundle: '分叉复用',
};

const NODE_MAP: Record<string, string> = {
  collect: 'ingestor',
  decompose_and_verify: 'decomposer',
  draft_and_review: 'writer',
  fork_from_bundle: 'orchestrator',
};

interface Props {
  checkpoints: TraceCheckpoint[];
  onFocusNode: (nodeId: string) => void;
}

export function TimelineWaterfall({ checkpoints, onFocusNode }: Props) {
  const [expanded, setExpanded] = useState(true);
  const chartRef = useRef<HTMLDivElement | null>(null);

  const totalMs = useMemo(
    () => checkpoints.reduce((acc, cp) => acc + Math.max(0, cp.latency_ms), 0),
    [checkpoints]
  );

  const bottleneck = useMemo(() => {
    if (checkpoints.length === 0) return null;
    return [...checkpoints].sort((a, b) => b.latency_ms - a.latency_ms)[0];
  }, [checkpoints]);

  useEffect(() => {
    if (!expanded || !chartRef.current || checkpoints.length === 0) return;
    const chart = echarts.init(chartRef.current);

    let cursor = 0;
    const seriesData = checkpoints.map((cp, idx) => {
      const start = cursor;
      const dur = Math.max(40, cp.latency_ms);
      cursor += dur;
      return {
        name: STAGE_LABEL[cp.node_name] || cp.node_name,
        value: [idx, start, start + dur, cp.latency_ms],
        nodeName: cp.node_name,
        summary: cp.summary,
        cost: cp.cost_usd,
        itemStyle: {
          color: STAGE_COLOR[cp.node_name] || '#2563EB',
          borderRadius: 6,
        },
      };
    });

    const maxEnd = Math.max(cursor, 500);
    chart.setOption({
      animationDuration: 260,
      grid: { left: 10, right: 16, top: 8, bottom: 24 },
      tooltip: {
        trigger: 'item',
        backgroundColor: '#FFFFFF',
        borderColor: '#E2E8F0',
        borderWidth: 1,
        textStyle: { color: '#111827', fontSize: 12 },
        formatter: (params: { data?: { name: string; value: number[]; summary: string; cost: number } }) => {
          const d = params.data;
          if (!d) return '';
          const ms = d.value[3];
          return `<strong>${d.name}</strong><br/>耗时：${(ms / 1000).toFixed(2)}s (${ms}ms)` +
            (d.cost > 0 ? `<br/>费用：$${d.cost.toFixed(4)}` : '') +
            `<br/><span style="color:#64748B;font-size:11px">${d.summary}</span>`;
        },
      },
      xAxis: {
        type: 'value',
        min: 0,
        max: maxEnd,
        axisLine: { lineStyle: { color: '#E2E8F0' } },
        splitLine: { lineStyle: { color: '#F1F5F9', type: 'dashed' } },
        axisLabel: {
          color: '#64748B',
          fontSize: 10,
          formatter: (val: number) => `${(val / 1000).toFixed(1)}s`,
        },
      },
      yAxis: {
        type: 'category',
        show: false,
        data: ['pipeline'],
      },
      series: [
        {
          type: 'custom',
          renderItem: (_params: unknown, api: {
            value: (idx: number) => number;
            coord: (val: [number, number]) => [number, number];
            size: (val: [number, number]) => [number, number];
            style: () => Record<string, unknown>;
          }) => {
            const start = api.coord([api.value(1), 0]);
            const end = api.coord([api.value(2), 0]);
            const h = 28;
            const y = start[1] - h / 2;
            const w = Math.max(14, end[0] - start[0] - 4);
            return {
              type: 'rect',
              shape: { x: start[0] + 1, y, width: w, height: h, r: 6 },
              style: api.style(),
            };
          },
          encode: { x: [1, 2], y: 0 },
          data: seriesData,
        },
      ],
    });

    chart.on('click', (params: { data?: unknown }) => {
      const nn = (params.data as { nodeName?: string } | null | undefined)?.nodeName;
      if (nn && NODE_MAP[nn]) onFocusNode(NODE_MAP[nn]);
    });

    const onResize = () => chart.resize();
    window.addEventListener('resize', onResize);
    return () => {
      window.removeEventListener('resize', onResize);
      chart.dispose();
    };
  }, [expanded, checkpoints, onFocusNode]);

  return (
    <section className={`wf-dock ${expanded ? 'expanded' : 'collapsed'}`}>
      <div className="wf-head" onClick={() => setExpanded((e) => !e)}>
        <div className="wf-head-left">
          <Clock size={14} className="wf-icon" />
          <strong>执行时间线 · ECharts Flame</strong>
          <span className="wf-sub">单次真实检查点耗时分布（点击条段聚焦对应节点）</span>
        </div>
        <div className="wf-head-right tabular">
          {bottleneck && totalMs > 0 ? (
            <span className="wf-bottleneck">
              瓶颈：{STAGE_LABEL[bottleneck.node_name] || bottleneck.node_name}{' '}
              {(bottleneck.latency_ms / 1000).toFixed(2)}s（{Math.round((bottleneck.latency_ms / totalMs) * 100)}%）
            </span>
          ) : (
            <span className="wf-muted">—</span>
          )}
          <span className="wf-total">总耗时 {(totalMs / 1000).toFixed(2)}s</span>
          <button type="button" className="wf-toggle" aria-label={expanded ? '折叠时间轴' : '展开时间轴'}>
            {expanded ? <ChevronDown size={15} /> : <ChevronUp size={15} />}
          </button>
        </div>
      </div>

      {expanded && (
        <div className="wf-body">
          {checkpoints.length === 0 ? (
            <div className="wf-empty">当前任务尚无已落盘的检查点耗时记录（显示为 —）。</div>
          ) : (
            <>
              <div ref={chartRef} className="wf-chart" />
              <div className="wf-legend tabular">
                {checkpoints.map((cp) => (
                  <button
                    key={cp.id}
                    type="button"
                    className="wf-leg-item"
                    onClick={() => NODE_MAP[cp.node_name] && onFocusNode(NODE_MAP[cp.node_name])}
                  >
                    <span className="wf-dot" style={{ backgroundColor: STAGE_COLOR[cp.node_name] || '#2563EB' }} />
                    <span>{STAGE_LABEL[cp.node_name] || cp.node_name}</span>
                    <strong>{(cp.latency_ms / 1000).toFixed(2)}s</strong>
                  </button>
                ))}
              </div>
            </>
          )}
        </div>
      )}
    </section>
  );
}
