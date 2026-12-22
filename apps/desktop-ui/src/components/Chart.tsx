import { useEffect, useRef, useState } from 'react';
import { formatNumber } from '../format';

export interface ChartSeries {
  name: string;
  color?: string;
  values: number[];
}

interface ChartProps {
  labels: string[];
  series: ChartSeries[];
  kind?: 'line' | 'bar';
  formatValue?: (value: number) => string;
}

const HEIGHT = 280;
const MIN_WIDTH = 320;
const MARGIN = { top: 18, right: 20, bottom: 40, left: 60 };
const COLORS = [
  'var(--chart-1)',
  'var(--chart-2)',
  'var(--chart-3)',
  'var(--chart-4)',
  'var(--chart-5)',
];

function niceMax(value: number): number {
  if (value <= 0 || !Number.isFinite(value)) {
    return 1;
  }
  const exponent = Math.floor(Math.log10(value));
  const base = Math.pow(10, exponent);
  const fraction = value / base;
  const niceFraction = fraction <= 1 ? 1 : fraction <= 2 ? 2 : fraction <= 5 ? 5 : 10;
  return niceFraction * base;
}

export default function Chart({
  labels,
  series,
  kind = 'line',
  formatValue = formatNumber,
}: ChartProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [width, setWidth] = useState(760);

  useEffect(() => {
    const element = containerRef.current;
    if (!element) {
      return;
    }
    const update = () => {
      setWidth(Math.max(MIN_WIDTH, Math.round(element.clientWidth)));
    };
    update();
    if (typeof ResizeObserver === 'undefined') {
      window.addEventListener('resize', update);
      return () => window.removeEventListener('resize', update);
    }
    const observer = new ResizeObserver(update);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  const plotW = width - MARGIN.left - MARGIN.right;
  const plotH = HEIGHT - MARGIN.top - MARGIN.bottom;
  const pointCount = labels.length;
  const allValues = series.flatMap((s) => s.values);
  const maxValue = Math.max(0, ...allValues);
  const yMax = niceMax(maxValue);

  const yFor = (value: number) => MARGIN.top + plotH - (Math.max(0, value) / yMax) * plotH;
  const baselineY = MARGIN.top + plotH;

  const xForLine = (index: number) => {
    if (pointCount <= 1) {
      return MARGIN.left + plotW / 2;
    }
    return MARGIN.left + (index * plotW) / (pointCount - 1);
  };

  const labelIndexes: number[] = [];
  if (pointCount > 0) {
    const maxLabels = Math.max(3, Math.floor(width / 120));
    const step = Math.max(1, Math.ceil(pointCount / maxLabels));
    for (let i = 0; i < pointCount; i += step) {
      labelIndexes.push(i);
    }
    const last = pointCount - 1;
    if (labelIndexes[labelIndexes.length - 1] !== last) {
      const previous = labelIndexes[labelIndexes.length - 1] ?? -step;
      if (last - previous >= Math.max(1, Math.floor(step / 2))) {
        labelIndexes.push(last);
      }
    }
  }

  if (pointCount === 0) {
    return (
      <div className="chart" ref={containerRef}>
        <div className="chart-empty">该时间范围内暂无统计数据</div>
      </div>
    );
  }

  const ticks = [0, 0.25, 0.5, 0.75, 1];

  return (
    <div className="chart" ref={containerRef}>
      <div className="chart-legend">
        {series.map((s, index) => (
          <span className="legend-item" key={`${s.name}-${index}`}>
            <span
              className="legend-swatch"
              style={{ backgroundColor: s.color || COLORS[index % COLORS.length] }}
            />
            {s.name}
          </span>
        ))}
      </div>
      <svg
        viewBox={`0 0 ${width} ${HEIGHT}`}
        width="100%"
        height={HEIGHT}
        preserveAspectRatio="xMidYMid meet"
        role="img"
        aria-label="时间序列图表"
      >
        {ticks.map((ratio) => {
          const value = yMax * ratio;
          const y = yFor(value);
          return (
            <g key={ratio}>
              <line
                className="chart-grid-line"
                x1={MARGIN.left}
                x2={MARGIN.left + plotW}
                y1={y}
                y2={y}
              />
              <text x={MARGIN.left - 8} y={y + 4} textAnchor="end" className="chart-axis-text">
                {formatValue(value)}
              </text>
            </g>
          );
        })}
        <line
          className="chart-baseline"
          x1={MARGIN.left}
          x2={MARGIN.left + plotW}
          y1={baselineY}
          y2={baselineY}
        />

        {kind === 'line'
          ? series.map((s, seriesIndex) => {
              const color = s.color || COLORS[seriesIndex % COLORS.length];
              const points = s.values
                .map((value, index) => `${xForLine(index)},${yFor(value)}`)
                .join(' ');
              return (
                <g key={`${s.name}-${seriesIndex}`}>
                  <polyline
                    points={points}
                    fill="none"
                    strokeWidth={2.2}
                    strokeLinejoin="round"
                    strokeLinecap="round"
                    style={{ stroke: color }}
                  />
                  {s.values.map((value, index) => (
                    <circle
                      key={index}
                      cx={xForLine(index)}
                      cy={yFor(value)}
                      r={pointCount <= 60 ? 2.6 : 1.5}
                      strokeWidth={1.2}
                      style={{ fill: color, stroke: 'var(--surface)' }}
                    >
                      <title>{`${labels[index] ?? ''} · ${s.name}: ${formatValue(value)}`}</title>
                    </circle>
                  ))}
                </g>
              );
            })
          : (() => {
              const slotW = plotW / pointCount;
              const seriesCount = Math.max(1, series.length);
              const groupW = slotW * 0.72;
              const barW = groupW / seriesCount;
              return series.map((s, seriesIndex) => {
                const color = s.color || COLORS[seriesIndex % COLORS.length];
                return (
                  <g key={`${s.name}-${seriesIndex}`}>
                    {s.values.map((value, index) => {
                      const x =
                        MARGIN.left +
                        index * slotW +
                        (slotW - groupW) / 2 +
                        seriesIndex * barW;
                      const y = yFor(value);
                      const barHeight = Math.max(0, baselineY - y);
                      return (
                        <rect
                          key={index}
                          x={x}
                          y={y}
                          width={Math.max(1, barW - 1)}
                          height={barHeight}
                          rx={2}
                          style={{ fill: color }}
                        >
                          <title>{`${labels[index] ?? ''} · ${s.name}: ${formatValue(value)}`}</title>
                        </rect>
                      );
                    })}
                  </g>
                );
              });
            })()}

        {labelIndexes.map((index) => {
          const x =
            kind === 'line'
              ? xForLine(index)
              : MARGIN.left + (index + 0.5) * (plotW / pointCount);
          return (
            <text
              key={index}
              x={x}
              y={HEIGHT - 14}
              textAnchor="middle"
              className="chart-axis-text"
            >
              {labels[index]}
            </text>
          );
        })}
      </svg>
    </div>
  );
}
