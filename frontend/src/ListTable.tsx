import { Children, type ComponentProps } from 'react';
import Table, { TableData, TableRow } from '@/elements/data-display/Table.tsx';

/** A table without pages. The panel's own table only shows its empty text when it has pages. */
export default function ListTable({ empty, children, ...props }: ComponentProps<typeof Table>) {
  const isEmpty = Children.count(children) === 0 && !props.loading && !props.error;

  return (
    <Table {...props}>
      {isEmpty ? (
        <TableRow>
          <TableData colSpan={props.columns.length} className='whitespace-normal'>
            {empty}
          </TableData>
        </TableRow>
      ) : (
        children
      )}
    </Table>
  );
}
