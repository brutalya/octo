import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ChatInput } from './ChatInput';
import { setNodeBase } from '../api/client';
import { useFilesStore } from '../stores/files';
import { useAttachStore } from '../stores/attach';
import { attachDir } from '../lib/files';

describe('ChatInput', () => {
  it('shows the model of its thread under the text', () => {
    const thread = {
      id: 't1', title: 'T', provider: 'claude', space: 'public', approval: 'confirm', model: 'opus', effort: 'max',
      cwd: null, origin: 'octo', context: null, created_at: 0, updated_at: 0,
    } as const;
    render(<ChatInput thread={thread} streaming={false} onSend={() => {}} onStop={() => {}} />);
    expect(screen.getByRole('button', { name: /^Model: opus · Max/ })).toBeInTheDocument();
  });

  it('has no model chip without a thread', () => {
    render(<ChatInput streaming={false} onSend={() => {}} onStop={() => {}} />);
    expect(screen.queryByRole('button', { name: /^Model/ })).toBeNull();
  });

  it('Enter sends and clears', async () => {
    const onSend = vi.fn();
    render(<ChatInput streaming={false} onSend={onSend} onStop={() => {}} />);
    const box = screen.getByRole('textbox');
    await userEvent.type(box, 'hello{Enter}');
    expect(onSend).toHaveBeenCalledWith('hello', []);
    expect(box).toHaveValue('');
  });

  it('Shift+Enter inserts a newline', async () => {
    const onSend = vi.fn();
    render(<ChatInput streaming={false} onSend={onSend} onStop={() => {}} />);
    const box = screen.getByRole('textbox');
    await userEvent.type(box, 'a{Shift>}{Enter}{/Shift}b');
    expect(onSend).not.toHaveBeenCalled();
    expect(box).toHaveValue('a\nb');
  });

  it('does not send blank input', async () => {
    const onSend = vi.fn();
    render(<ChatInput streaming={false} onSend={onSend} onStop={() => {}} />);
    await userEvent.type(screen.getByRole('textbox'), '   {Enter}');
    expect(onSend).not.toHaveBeenCalled();
  });

  it('shows stop instead of send while streaming and blocks Enter', async () => {
    const onSend = vi.fn();
    const onStop = vi.fn();
    render(<ChatInput streaming onSend={onSend} onStop={onStop} />);
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull();
    await userEvent.type(screen.getByRole('textbox'), 'x{Enter}');
    expect(onSend).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Stop' }));
    expect(onStop).toHaveBeenCalled();
  });
});

describe('ChatInput attachments', () => {
  const files = [
    { path: 'a.md', kind: 'file' as const, size: 1, modified: 1 },
    { path: 'dir', kind: 'dir' as const, size: 0, modified: 1 },
  ];
  beforeEach(() => {
    useAttachStore.setState({ fromFiles: [] });
    useFilesStore.setState({ entries: { private: [], public: files }, load: vi.fn(async () => {}) });
  });

  const dropTree = (path: string, space = 'public') =>
    fireEvent.drop(screen.getByTestId('chat-input'), {
      dataTransfer: {
        getData: (t: string) => (t === 'application/x-octo-file' ? JSON.stringify({ space, path }) : ''),
        types: ['application/x-octo-file'],
      },
    });

  it('files picked in Files show as one chip, are sent and then cleared', async () => {
    console.log('[Step 1/3] three files were attached from the Files panel');
    useAttachStore.setState({ fromFiles: [
      { space: 'public', path: 'a.md' }, { space: 'public', path: 'docs/b.md' }, { space: 'private', path: 's.md' },
    ] });
    const onSend = vi.fn();
    render(<ChatInput space="public" streaming={false} onSend={onSend} onStop={() => {}} />);
    console.log('[Step 2/3] one chip for the ones of this space; it lists them on click');
    await userEvent.click(screen.getByRole('button', { name: '2 files from Files' }));
    expect(screen.getByRole('list', { name: 'Files from Files' })).toHaveTextContent('docs/b.md');
    console.log('[Step 3/3] sending carries them and clears the picks');
    await userEvent.type(screen.getByRole('textbox'), 'hi{Enter}');
    expect(onSend).toHaveBeenCalledWith('hi', [{ space: 'public', path: 'a.md' }, { space: 'public', path: 'docs/b.md' }]);
    expect(useAttachStore.getState().fromFiles).toEqual([]);
    expect(screen.queryByText(/from Files/)).toBeNull();
  });

  it('the Files chip can be removed', async () => {
    useAttachStore.setState({ fromFiles: [{ space: 'public', path: 'a.md' }] });
    const onSend = vi.fn();
    render(<ChatInput space="public" streaming={false} onSend={onSend} onStop={() => {}} />);
    await userEvent.click(screen.getByRole('button', { name: 'Remove files from Files' }));
    await userEvent.type(screen.getByRole('textbox'), 'hi{Enter}');
    expect(onSend).toHaveBeenCalledWith('hi', []);
  });

  it('a rejected send gives the picks back', async () => {
    useAttachStore.setState({ fromFiles: [{ space: 'public', path: 'a.md' }] });
    render(<ChatInput space="public" streaming={false} onSend={async () => false} onStop={() => {}} />);
    await userEvent.type(screen.getByRole('textbox'), 'hi{Enter}');
    await vi.waitFor(() => expect(useAttachStore.getState().fromFiles).toEqual([{ space: 'public', path: 'a.md' }]));
  });

  it('chip can be removed', async () => {
    const onSend = vi.fn();
    render(<ChatInput space="public" streaming={false} onSend={onSend} onStop={() => {}} />);
    dropTree('a.md');
    await userEvent.click(screen.getByRole('button', { name: 'Remove a.md' }));
    await userEvent.type(screen.getByRole('textbox'), 'hi{Enter}');
    expect(onSend).toHaveBeenCalledWith('hi', []);
  });

  it('dragging a tree file onto the input attaches it', () => {
    render(<ChatInput space="public" streaming={false} onSend={() => {}} onStop={() => {}} />);
    const data = JSON.stringify({ space: 'public', path: 'a.md' });
    fireEvent.drop(screen.getByTestId('chat-input'), {
      dataTransfer: { getData: (t: string) => (t === 'application/x-octo-file' ? data : ''), types: ['application/x-octo-file'] },
    });
    expect(screen.getByText('a.md')).toBeInTheDocument();
  });

  it('ignores files dragged from the other space', () => {
    render(<ChatInput space="public" streaming={false} onSend={() => {}} onStop={() => {}} />);
    const data = JSON.stringify({ space: 'private', path: 'secret.md' });
    fireEvent.drop(screen.getByTestId('chat-input'), {
      dataTransfer: { getData: () => data, types: ['application/x-octo-file'] },
    });
    expect(screen.queryByText('secret.md')).toBeNull();
  });
});

describe('ChatInput disabled', () => {
  it('disables send and does not submit', async () => {
    const onSend = vi.fn();
    render(<ChatInput streaming={false} disabled onSend={onSend} onStop={() => {}} />);
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
    await userEvent.type(screen.getByRole('textbox'), 'hi{Enter}');
    expect(onSend).not.toHaveBeenCalled();
  });
});

describe('ChatInput restore', () => {
  it('restores the text when onSend resolves false', async () => {
    const onSend = vi.fn(async () => false);
    render(<ChatInput streaming={false} onSend={onSend} onStop={() => {}} />);
    const box = screen.getByRole('textbox');
    await userEvent.type(box, 'hello{Enter}');
    await vi.waitFor(() => expect(box).toHaveValue('hello'));
  });

  it('attachment chip shows the basename with the full path as title', async () => {
    useFilesStore.setState({ entries: { private: [], public: [{ path: 'docs/a.md', kind: 'file', size: 1, modified: 1 }] } });
    render(<ChatInput space="public" streaming={false} onSend={() => {}} onStop={() => {}} />);
    fireEvent.drop(screen.getByTestId('chat-input'), {
      dataTransfer: { getData: () => JSON.stringify({ space: 'public', path: 'docs/a.md' }), types: ['application/x-octo-file'] },
    });
    expect(screen.getByTitle('docs/a.md')).toHaveTextContent('a.md');
    expect(screen.getByTitle('docs/a.md')).not.toHaveTextContent('docs');
  });

  it('paperclip uploads into the chat\'s attachments folder and attaches it', async () => {
    const upload = vi.fn(async (_s: string, d: string, fs: File[]) =>
      fs.map((f) => ({ path: `${d}/${f.name}`, kind: 'file' as const, size: f.size, modified: 1 })),
    );
    useFilesStore.setState({ entries: { private: [], public: [] }, upload });
    const onSend = vi.fn();
    render(<ChatInput space="public" title="Trip plan" streaming={false} onSend={onSend} onStop={() => {}} />);
    console.log('[Step 1/2] picking a file uploads it to Attachments/<today> Trip plan');
    const file = new File(['png'], 'photo.png', { type: 'image/png' });
    await userEvent.upload(screen.getByLabelText('Upload attachment'), file);
    const dir = upload.mock.calls[0][1];
    expect(dir).toMatch(/^Attachments\/\d{4}-\d{2}-\d{2} Trip plan$/);
    console.log('[Step 2/2] what the server stored is attached');
    expect(await screen.findByText('photo.png')).toBeInTheDocument();
    await userEvent.type(screen.getByRole('textbox'), 'look{Enter}');
    expect(onSend).toHaveBeenCalledWith('look', [{ space: 'public', path: `${dir}/photo.png` }]);
  });

  it('a chat on another device uploads its attachments there, not to this device', async () => {
    setNodeBase('lin');
    vi.stubGlobal('fetch', vi.fn(async () => new Response('[]')));
    const upload = vi.fn(async () => []);
    useFilesStore.setState({ entries: { private: [], public: [] }, upload });
    render(<ChatInput space="public" streaming={false} onSend={vi.fn()} onStop={() => {}} />);
    const file = new File(['x'], 'a.txt');
    fireEvent.drop(screen.getByTestId('chat-input'), { dataTransfer: { files: [file], types: ['Files'], getData: () => '' } });
    await vi.waitFor(() => expect(upload).toHaveBeenCalledWith('public', expect.any(String), [file], 'lin'));
    setNodeBase(null);
    vi.unstubAllGlobals();
  });

  it('a name in Public is taken also when that file is not on the device of the chat', async () => {
    setNodeBase('lin');
    vi.stubGlobal('fetch', vi.fn(async () => new Response('[]')));
    const names: string[] = [];
    const upload = vi.fn(async (_s: string, _d: string, fs: File[]) => {
      names.push(...fs.map((f) => f.name));
      return [];
    });
    const taken = { path: `${attachDir(undefined)}/a.txt`, kind: 'file' as const, size: 1, modified: 1 };
    useFilesStore.setState({ entries: { private: [], public: [taken] }, upload });
    render(<ChatInput space="public" streaming={false} onSend={vi.fn()} onStop={() => {}} />);
    const file = new File(['x'], 'a.txt');
    fireEvent.drop(screen.getByTestId('chat-input'), { dataTransfer: { files: [file], types: ['Files'], getData: () => '' } });
    await vi.waitFor(() => expect(names).toEqual(['a (1).txt']));
    setNodeBase(null);
    vi.unstubAllGlobals();
  });

  it('files dropped from the computer are uploaded and attached', async () => {
    const upload = vi.fn(async (_s: string, _d: string, fs: File[]) =>
      fs.map((f) => ({ path: f.name, kind: 'file' as const, size: f.size, modified: 1 })),
    );
    useFilesStore.setState({ entries: { private: [], public: [] }, upload });
    render(<ChatInput space="public" streaming={false} onSend={vi.fn()} onStop={() => {}} />);
    const file = new File(['%PDF'], 'labs.pdf', { type: 'application/pdf' });
    fireEvent.drop(screen.getByTestId('chat-input'), { dataTransfer: { files: [file], types: ['Files'], getData: () => '' } });
    expect(await screen.findByText('labs.pdf')).toBeInTheDocument();
    expect(upload).toHaveBeenCalledWith('public', expect.stringMatching(/^Attachments\/\d{4}-\d{2}-\d{2}$/), [file], null);
  });

  it('a pasted screenshot is uploaded under a fresh name and attached', async () => {
    const upload = vi.fn(async (_s: string, _d: string, fs: File[]) =>
      fs.map((f) => ({ path: f.name, kind: 'file' as const, size: f.size, modified: 1 })),
    );
    useFilesStore.setState({ entries: { private: [], public: [] }, upload });
    render(<ChatInput space="public" streaming={false} onSend={vi.fn()} onStop={() => {}} />);
    const shot = new File(['png'], 'image.png', { type: 'image/png' });
    fireEvent.paste(screen.getByRole('textbox'), { clipboardData: { files: [shot], getData: () => '' } });
    const chip = await screen.findByText(/^pasted-\d{8}-\d{6}\.png$/);
    expect(chip).toBeInTheDocument();
    const sent = upload.mock.calls[0][2][0];
    expect(sent.name).toMatch(/^pasted-/);
    expect(sent.type).toBe('image/png');
  });

  it('pasting plain text does not upload anything', async () => {
    const upload = vi.fn(async () => []);
    useFilesStore.setState({ upload });
    render(<ChatInput space="public" streaming={false} onSend={vi.fn()} onStop={() => {}} />);
    fireEvent.paste(screen.getByRole('textbox'), { clipboardData: { files: [], getData: () => 'hello' } });
    expect(upload).not.toHaveBeenCalled();
  });

  it('an upload never overwrites a file of the same name', async () => {
    const upload = vi.fn(async (_s: string, _d: string, fs: File[]) =>
      fs.map((f) => ({ path: f.name, kind: 'file' as const, size: f.size, modified: 1 })),
    );
    const day = attachDir(null);
    useFilesStore.setState({ entries: { private: [], public: [{ path: `${day}/a.md`, kind: 'file', size: 1, modified: 1 }] }, upload });
    render(<ChatInput space="public" streaming={false} onSend={vi.fn()} onStop={() => {}} />);
    await userEvent.upload(screen.getByLabelText('Upload attachment'), new File(['new'], 'a.md'));
    expect(await screen.findByText('a (1).md')).toBeInTheDocument();
    expect(upload.mock.calls[0][2][0].name).toBe('a (1).md');
  });

  it('shows that an upload is running and when it failed', async () => {
    let finish: (v: never[]) => void = () => {};
    const upload = vi.fn(() => new Promise<never[]>((r) => (finish = r)));
    useFilesStore.setState({ entries: { private: [], public: [] }, upload, error: null });
    render(<ChatInput space="public" streaming={false} onSend={vi.fn()} onStop={() => {}} />);
    await userEvent.upload(screen.getByLabelText('Upload attachment'), new File(['x'], 'big.pdf'));
    expect(await screen.findByRole('status')).toHaveTextContent('Uploading big.pdf');
    useFilesStore.setState({ error: 'file too large' });
    finish([]);
    expect(await screen.findByRole('alert')).toHaveTextContent('big.pdf: file too large');
  });
});

