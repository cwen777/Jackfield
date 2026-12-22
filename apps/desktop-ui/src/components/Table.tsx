import { Fragment, type ReactNode } from 'react';

export interface Column<T> {
  key: string;
  header: ReactNode;
  render: (row: T, index: number) => ReactNode;
  className?: string;
}

interface TableProps<T> {
  columns: Column<T>[];
  rows: T[];
  rowKey: (row: T, index: number) => string;
  emptyText?: string;
  onRowClick?: (row: T) => void;
  dense?: boolean;
  renderSubRow?: (row: T, index: number) => ReactNode | null;
}

export default function Table<T>({
  columns,
  rows,
  rowKey,
  emptyText = '暂无数据',
  onRowClick,
  dense = false,
  renderSubRow,
}: TableProps<T>) {
  return (
    <div className="table-wrap">
      <table className={`data-table${dense ? ' data-table-dense' : ''}`}>
        <thead>
          <tr>
            {columns.map((column) => (
              <th key={column.key} className={column.className}>
                {column.header}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.length === 0 ? (
            <tr>
              <td colSpan={columns.length} className="table-empty">
                {emptyText}
              </td>
            </tr>
          ) : (
            rows.map((row, index) => {
              const subRow = renderSubRow ? renderSubRow(row, index) : null;
              return (
                <Fragment key={rowKey(row, index)}>
                  <tr
                    className={onRowClick ? 'clickable' : undefined}
                    onClick={onRowClick ? () => onRowClick(row) : undefined}
                  >
                    {columns.map((column) => (
                      <td key={column.key} className={column.className}>
                        {column.render(row, index)}
                      </td>
                    ))}
                  </tr>
                  {subRow ? (
                    <tr className="subrow">
                      <td colSpan={columns.length}>{subRow}</td>
                    </tr>
                  ) : null}
                </Fragment>
              );
            })
          )}
        </tbody>
      </table>
    </div>
  );
}