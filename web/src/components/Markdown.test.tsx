import { describe, it, expect, afterEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import { Markdown } from './Markdown';

afterEach(() => {
  delete (window as { __OCTO_APP__?: boolean }).__OCTO_APP__;
});

describe('Markdown', () => {
  it('in the app, links are plain navigations (the app opens them in the system browser)', () => {
    (window as { __OCTO_APP__?: boolean }).__OCTO_APP__ = true;
    render(<Markdown>{'[x](https://e.com) and https://bare.example/p'}</Markdown>);
    for (const name of ['x', 'https://bare.example/p']) {
      const a = screen.getByRole('link', { name });
      expect(a).not.toHaveAttribute('target');
      expect(a).toHaveAttribute('rel', 'noopener noreferrer');
    }
  });

  it('opens links externally', () => {
    render(<Markdown>{'[x](https://e.com)'}</Markdown>);
    const a = screen.getByRole('link', { name: 'x' });
    expect(a).toHaveAttribute('target', '_blank');
    expect(a).toHaveAttribute('rel', 'noopener noreferrer');
  });

  it('never loads images; renders a link with the alt text', () => {
    const { container } = render(<Markdown>{'![pixel](https://t.example/p.gif)'}</Markdown>);
    expect(container.querySelector('img')).toBeNull();
    expect(screen.getByRole('link', { name: 'pixel' })).toHaveAttribute('href', 'https://t.example/p.gif');
  });

  it('fenced code without a language gets no inline styling', () => {
    const { container } = render(<Markdown>{'```\nplain\n```'}</Markdown>);
    expect(container.querySelector('pre code')?.className).not.toMatch(/bg-slate-100|px-1/);
  });

  it('long words and paths may break anywhere; code blocks scroll in their own box', () => {
    const { container } = render(<Markdown>{'see `C:\\Users\\Administrator\\AppData`\n\n```\nlong line\n```'}</Markdown>);
    expect((container.firstChild as HTMLElement).className).toContain('[overflow-wrap:anywhere]');
    expect(container.querySelector('pre')?.className).toContain('overflow-x-auto');
  });
});
