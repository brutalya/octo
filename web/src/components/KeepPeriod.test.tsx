import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { KeepPeriod } from './KeepPeriod';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
let guest: boolean;
let put: unknown[];
beforeEach(() => {
  guest = false;
  put = [];
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url === '/api/network') return json({ guest });
      if (url === '/api/public/period/loses?days=7') return json({ files: 14 });
      if (url === '/api/public/period/loses?days=0') return json({ files: 1 });
      if (init?.method === 'PUT') {
        put.push(JSON.parse(init.body as string));
        return new Response(null, { status: 204 });
      }
      return json({ days: 30 });
    }),
  );
});
afterEach(() => vi.unstubAllGlobals());
const select = () => screen.findByRole('combobox', { name: 'Keep deleted files and old versions' });

describe('KeepPeriod', () => {
  it('longer applies at once', async () => {
    render(<KeepPeriod />);
    await vi.waitFor(async () => expect(await select()).toBeEnabled());
    await userEvent.selectOptions(await select(), '90 days');
    expect(put).toEqual([{ days: 90 }]);
    expect(await select()).toHaveValue('90');
  });

  it('shorter says what is lost first; Cancel leaves it', async () => {
    render(<KeepPeriod />);
    await vi.waitFor(async () => expect(await select()).toBeEnabled());
    await userEvent.selectOptions(await select(), '7 days');
    expect(await screen.findByRole('alertdialog', { name: 'Keep them for 7 days instead of 30?' })).toHaveTextContent(
      '14 files deleted or replaced more than 7 days ago are lost for good.',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(await select()).toHaveValue('30');
    expect(put).toEqual([]);
    await userEvent.selectOptions(await select(), 'Do not keep');
    expect(await screen.findByRole('alertdialog')).toHaveTextContent('1 file deleted or replaced is lost for good.');
    await userEvent.click(screen.getByRole('button', { name: 'Change' }));
    expect(put).toEqual([{ days: 0 }]);
  });

  it('a guest sees it but does not decide', async () => {
    guest = true;
    render(<KeepPeriod />);
    expect(await select()).toBeDisabled();
  });
});
