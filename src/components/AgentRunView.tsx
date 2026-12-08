import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, Check, Cpu, Files, Search, Terminal, Users } from 'lucide-react';
import type { AgentLane, AgentToolEvent, ReviewOrchestrationState } from '../../shared/types';
import type { NormalizedUsage } from '../usage';
import { formatDuration } from '../workbench';
import { Markdown } from './Report';
import { ScrollArea } from './ScrollArea';
import { TokenUsagePill } from './TokenUsagePill';

/** 独立的实时耗时计时器，仅自身每秒刷新，不触发父级流式正文或流程图重绘。 */
export function ElapsedTimer({
  startedAt,
  minNow = 0,
  className,
}: {
  startedAt: number;
  minNow?: number;
  className?: string;
}) {
  const minNowRef = useRef(minNow);
  useLayoutEffect(() => {
    minNowRef.current = minNow;
  }, [minNow]);
  const [now, setNow] = useState(() => Math.max(Date.now(), minNow));
  useEffect(() => {
    setNow(Math.max(Date.now(), minNowRef.current));
    const timer = setInterval(() => {
      setNow((prev) => Math.max(prev, Date.now(), minNowRef.current));
    }, 1000);
    return () => clearInterval(timer);
  }, [startedAt]);
  return (
    <span className={className ? `tabular ${className}` : 'tabular'}>{formatDuration(now - startedAt)}</span>
  );
}

function toolIcon(kind: string) {
  if (kind === 'execute') return <Terminal size={11} />;
  if (kind === 'read' || kind === 'edit') return <Files size={11} />;
  return <Search size={11} />;
}

function LaneCard({ lane }: { lane: AgentLane }) {
  const { t } = useTranslation(['workbench', 'common']);
  const status =
    lane.status === 'done' ? (
      <Check size={13} className="lane-ok" />
    ) : lane.status === 'running' ? (
      <span className="spinner sm" />
    ) : lane.status === 'failed' ? (
      <AlertTriangle size={13} className="lane-fail" />
    ) : (
      <span className="lane-dot" />
    );
  return (
    <div className={`lane ${lane.status}`}>
      <div className="lane-top">
        <span className="lane-ic">
          <Users size={13} />
        </span>
        <span className="lane-name" title={lane.name}>
          {lane.name}
        </span>
        {status}
      </div>
      <div className="lane-role">{lane.role || t('workbench:agent.subagentRole')}</div>
      <div className="lane-act" title={lane.detail}>
        {lane.detail ||
          (lane.status === 'idle'
            ? t('workbench:agent.waitingDispatch')
            : lane.status === 'done'
              ? t('workbench:agent.done')
              : t('workbench:agent.running'))}
      </div>
      <div className="lane-meta">
        <span>
          <Files size={10} /> {t('workbench:agent.readFiles', { count: lane.files.length })}
        </span>
        {lane.findings != null && (
          <span className={`fdg ${lane.findings ? '' : 'zero'}`}>
            <AlertTriangle size={10} /> {t('common:counts.findings', { count: lane.findings })}
          </span>
        )}
      </div>
      {lane.result && (
        <ScrollArea axis="both" viewportClassName="lane-result">
          {lane.result}
        </ScrollArea>
      )}
    </div>
  );
}

function ToolRow({ tool }: { tool: AgentToolEvent }) {
  const { t } = useTranslation('workbench');
  return (
    <div className={`tool-row ${tool.status}`}>
      <span className="tool-ic">{toolIcon(tool.kind)}</span>
      <span className="tool-title" title={tool.command || tool.title}>
        {tool.command || tool.title}
      </span>
      <span className="tool-status">
        {tool.status === 'completed'
          ? t('agent.toolDone')
          : tool.status === 'failed'
            ? t('agent.toolFailed')
            : t('agent.toolRunning')}
      </span>
    </div>
  );
}

/** 内置多代理审查的实时进度视图，复用主控卡片、阶段进度、并行专家泳道与工具流样式。 */
export function BuiltInMultiAgentView({
  title,
  scopeLabel,
  progress,
  orchestration,
  preview,
  usage,
  toolCalls,
  model,
}: {
  title: string;
  scopeLabel: string;
  progress?: string;
  orchestration: ReviewOrchestrationState;
  preview?: string;
  usage?: NormalizedUsage | null;
  toolCalls?: number;
  model?: string;
}) {
  const { t } = useTranslation(['workbench', 'common']);
  const lead = orchestration.lanes.find((l) => l.kind === 'lead');
  const subs = orchestration.lanes.filter((l) => l.kind === 'sub');
  const recentTools = orchestration.tools.slice(-6);

  return (
    <div className="run builtin-multi-run">
      <div className="run-head">
        <h1>
          <Users size={18} /> {title}
        </h1>
        <span className="spacer" />
        <span className="sub">
          {scopeLabel} · <ElapsedTimer startedAt={orchestration.startedAt} minNow={orchestration.updatedAt} />
        </span>
        {usage && (
          <TokenUsagePill
            usage={usage}
            toolCalls={toolCalls}
            model={model}
            prefix={t('common:usage.consumedPrefix')}
            live
          />
        )}
      </div>

      {orchestration.phases.length > 0 && (
        <div className="phases">
          {orchestration.phases.map((phase, i) => (
            <span key={i} className={`phase ${phase.status}`}>
              <span className="pn">
                {phase.status === 'completed' ? (
                  <Check size={9} />
                ) : phase.status === 'in_progress' ? (
                  <span className="spinner sm" />
                ) : (
                  i + 1
                )}
              </span>
              {phase.label}
            </span>
          ))}
        </div>
      )}

      {lead && (
        <div className="lead">
          <span className="av">
            <Cpu size={16} />
          </span>
          <div className="lt">
            <div className="ln">
              {lead.name}{' '}
              <span className="lane-role">{lead.role || t('workbench:agent.orchestratorRole')}</span>{' '}
              {lead.status === 'done' ? (
                <Check size={13} className="lane-ok" />
              ) : (
                <span className="spinner sm" />
              )}
            </div>
            <div className="la">{lead.detail || progress || t('workbench:agent.orchestrating')}</div>
          </div>
        </div>
      )}

      {subs.length > 0 && (
        <div className="lanes">
          {subs.map((lane) => (
            <LaneCard key={lane.id} lane={lane} />
          ))}
        </div>
      )}

      {recentTools.length > 0 && (
        <div className="tool-feed">
          {recentTools.map((tool) => (
            <ToolRow key={tool.id} tool={tool} />
          ))}
        </div>
      )}

      {preview ? (
        <div className="run-report">
          <Markdown text={preview} streaming />
        </div>
      ) : (
        <div className="review-loading-lines">
          <span />
          <span />
          <span />
        </div>
      )}
    </div>
  );
}
