import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';

export interface ChecklistItem {
  value: string;
  label: string;
  note?: string;
  badge?: ReactNode;
  /** Always checked and disabled (e.g. already imported); not part of the selection. */
  locked?: boolean;
  lockedBadge?: ReactNode;
}

interface ModelChecklistProps {
  items: ChecklistItem[];
  selected: string[];
  onChange: (next: string[]) => void;
  disabled?: boolean;
  emptyText?: string;
  searchPlaceholder?: string;
}

export default function ModelChecklist({
  items,
  selected,
  onChange,
  disabled = false,
  emptyText = '暂无可选项',
  searchPlaceholder = '搜索模型…',
}: ModelChecklistProps) {
  const [search, setSearch] = useState('');
  const masterRef = useRef<HTMLInputElement | null>(null);

  const sorted = useMemo(
    () => [...items].sort((a, b) => a.label.localeCompare(b.label)),
    [items],
  );
  const selectedSet = useMemo(() => new Set(selected), [selected]);
  const selectableValues = useMemo(
    () => sorted.filter((item) => !item.locked).map((item) => item.value),
    [sorted],
  );
  const lockedCount = sorted.length - selectableValues.length;
  const selectableCount = selectableValues.length;
  const selectedCount = selectableValues.filter((value) => selectedSet.has(value)).length;
  const allSelected = selectableCount > 0 && selectedCount === selectableCount;
  const someSelected = selectedCount > 0 && !allSelected;

  useEffect(() => {
    if (masterRef.current) {
      masterRef.current.indeterminate = someSelected;
    }
  }, [someSelected]);

  const query = search.trim().toLowerCase();
  const visible = query
    ? sorted.filter(
        (item) =>
          item.label.toLowerCase().includes(query) ||
          (item.note ? item.note.toLowerCase().includes(query) : false),
      )
    : sorted;

  function toggle(value: string) {
    if (disabled) {
      return;
    }
    onChange(
      selectedSet.has(value)
        ? selected.filter((item) => item !== value)
        : [...selected, value],
    );
  }

  function selectAll() {
    if (disabled || selectableCount === 0) {
      return;
    }
    onChange(selectableValues);
  }

  function clearAll() {
    if (disabled || selectedCount === 0) {
      return;
    }
    onChange([]);
  }

  if (items.length === 0) {
    return <div className="checklist-empty">{emptyText}</div>;
  }

  return (
    <div className="checklist">
      <div className="checklist-toolbar">
        <div className="checklist-controls">
          <input
            ref={masterRef}
            type="checkbox"
            checked={allSelected}
            disabled={disabled || selectableCount === 0}
            aria-label="选择全部可选模型"
            onChange={(event) => {
              if (event.target.checked) {
                selectAll();
              } else {
                clearAll();
              }
            }}
          />
          <button
            type="button"
            className="btn btn-sm"
            onClick={selectAll}
            disabled={disabled || selectableCount === 0 || allSelected}
          >
            全选
          </button>
          <button
            type="button"
            className="btn btn-sm"
            onClick={clearAll}
            disabled={disabled || selectedCount === 0}
          >
            取消全选
          </button>
          <span className="checklist-count" aria-live="polite">
            已选 <strong>{selectedCount}</strong> / {selectableCount}
            {lockedCount > 0 ? (
              <span className="muted"> · 已存在 {lockedCount}</span>
            ) : null}
          </span>
        </div>
        <input
          type="search"
          className="checklist-search"
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          placeholder={searchPlaceholder}
          aria-label="搜索模型"
          disabled={disabled}
        />
      </div>
      <div className="checklist-items">
        {visible.length === 0 ? (
          <div className="checklist-empty">没有匹配「{search.trim()}」的模型</div>
        ) : (
          visible.map((item) => {
            const checked = item.locked === true || selectedSet.has(item.value);
            return (
              <label
                key={item.value}
                className={`checklist-item${item.locked ? ' disabled-row' : ''}`}
              >
                <input
                  type="checkbox"
                  checked={checked}
                  disabled={disabled || item.locked === true}
                  onChange={() => toggle(item.value)}
                />
                <span className="checklist-item-main">
                  <span className="mono checklist-label">{item.label}</span>
                  {item.note ? <span className="muted small">{item.note}</span> : null}
                </span>
                {item.badge}
                {item.locked ? (item.lockedBadge ?? null) : null}
              </label>
            );
          })
        )}
      </div>
    </div>
  );
}
