import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { GetConfirm, TransferStatus, TransferStrip } from './Transfers';
import { useTransfersStore } from '../stores/transfers';
import type { TransferView } from '../api/transfers';

const MB = 1024 * 1024;
const GB = 1024 * MB;
const view = (o: Partial<TransferView>): TransferView => ({
  id: 't1', space: 'public', path: 'a.bin', to_space: 'public', to_path: 'a.bin',
  from: 'lin', from_name: 'linux', bytes_done: 0, total: 0, state: 'queued', ...o,
});

beforeEach(() => {
  useTransfersStore.setState({ list: [], uploads: [], batch: [], free: { public: null, private: null } });
});

describe('TransferStatus (a file row)', () => {
  it('a running transfer shows done / total, the percent and a bar', () => {
    render(<TransferStatus t={view({ state: 'running', bytes_done: 12.4 * MB, total: 61 * MB })} onRetry={() => {}} />);
    expect(screen.getByText('12.4 / 61.0 MB · 20%')).toHaveClass('tabular-nums');
    const bar = screen.getByRole('progressbar');
    expect(bar).toHaveAttribute('aria-valuenow', '20');
    expect(bar.firstElementChild).toHaveStyle({ width: '20%' });
  });

  it('a queued transfer is waiting', () => {
    render(<TransferStatus t={view({ state: 'queued' })} onRetry={() => {}} />);
    expect(screen.getByText('waiting')).toBeInTheDocument();
    expect(screen.queryByRole('progressbar')).toBeNull();
  });

  it('a failed transfer says where it stopped and why, and offers Retry', async () => {
    const onRetry = vi.fn();
    render(
      <TransferStatus
        t={view({ state: 'failed', bytes_done: 140 * MB, total: 380 * MB, reason: 'linux went offline' })}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByText('Failed at 140 / 380 MB: linux went offline')).toHaveClass('text-red-500');
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(onRetry).toHaveBeenCalled();
  });
});

describe('TransferStrip', () => {
  it('is hidden while nothing moves', () => {
    const { container } = render(<TransferStrip />);
    expect(container).toBeEmptyDOMElement();
  });

  it('counts the run, sums the bytes and cancels everything', async () => {
    const cancelAll = vi.fn(async () => {});
    useTransfersStore.setState({
      cancelAll,
      batch: ['t1', 't2', 't3'],
      list: [
        view({ id: 't1', state: 'done', bytes_done: 2.4 * MB, total: 2.4 * MB }),
        view({ id: 't2', state: 'running', bytes_done: 10 * MB, total: 38.6 * MB }),
        view({ id: 't3', state: 'queued', total: 400 * MB }),
      ],
    });
    render(<TransferStrip />);
    expect(screen.getByText('Getting 2 of 3 · 12.4 MB / 441 MB')).toHaveClass('tabular-nums');
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '2');
    await userEvent.click(screen.getByRole('button', { name: 'Cancel all transfers' }));
    expect(cancelAll).toHaveBeenCalledTimes(1);
    // at phone width a text button with a big touch target takes the X's place
    const text = screen.getByRole('button', { name: 'Cancel' });
    expect(text).toHaveClass('max-md:min-h-11');
    await userEvent.click(text);
    expect(cancelAll).toHaveBeenCalledTimes(2);
  });

  it('uploads alone read as Uploading', () => {
    useTransfersStore.setState({
      batch: ['u1'],
      uploads: [{ id: 'u1', space: 'public', path: 'n.bin', done: 5 * MB, total: 10 * MB, state: 'running' }],
    });
    render(<TransferStrip />);
    expect(screen.getByText('Uploading 1 of 1 · 5.0 MB / 10.0 MB')).toBeInTheDocument();
  });
});

describe('GetConfirm', () => {
  it('names the count, the size and the free space here', async () => {
    const onGet = vi.fn();
    const onCancel = vi.fn();
    render(<GetConfirm count={3} bytes={2.4 * GB} device="pc" free={9.8 * GB} onGet={onGet} onCancel={onCancel} />);
    expect(screen.getByText('Get 3 files here?')).toBeInTheDocument();
    expect(screen.getByText('2.4 GB')).toBeInTheDocument();
    expect(screen.getByText('pc has 9.8 GB free.')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Get' }));
    expect(onGet).toHaveBeenCalled();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Cancel' }));
    expect(onCancel).toHaveBeenCalled();
  });

  it('says when it does not fit and does not offer Get', () => {
    render(<GetConfirm count={1} bytes={3 * GB} device="pc" free={1 * GB} onGet={() => {}} onCancel={() => {}} />);
    expect(screen.getByText('Get 1 file here?')).toBeInTheDocument();
    expect(screen.getByText('pc has 1.0 GB free. Not enough space.')).toHaveClass('text-red-500');
    expect(screen.getByRole('menuitem', { name: 'Get' })).toBeDisabled();
  });
});
