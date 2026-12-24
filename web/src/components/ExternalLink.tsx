import type { ComponentProps, MouseEvent, ReactNode } from 'react';

/** True inside the Octo app (set by its init script), where the app opens web links in the
 *  system browser from a plain navigation; Android has no new-window handler for _blank. */
export function inApp(): boolean {
  return (window as { __OCTO_APP__?: boolean }).__OCTO_APP__ === true;
}

/** The app's guard is asked about the frames of web ports too, which load what they like: a link
 *  followed in Octo itself has this ending while it is followed (`OUTSIDE` in octo-desktop). */
function follow(e: MouseEvent<HTMLAnchorElement>) {
  const a = e.currentTarget;
  if (!inApp() || !/^https?:/i.test(a.href) || a.href.startsWith(`${window.location.origin}/`)) return;
  const own = a.getAttribute('href') ?? '';
  a.href = `${a.href}#octo-outside`;
  // Back to what is shown and copied, once the browser took it.
  setTimeout(() => a.setAttribute('href', own));
}

export function ExternalLink({ href, children, ...rest }: { href?: string; children: ReactNode } & Pick<ComponentProps<'a'>, 'className' | 'aria-label'>) {
  return (
    <a href={href} target={inApp() ? undefined : '_blank'} rel="noopener noreferrer" onClick={follow} {...rest}>
      {children}
    </a>
  );
}

const URL_RE = /https?:\/\/[^\s<>"]+/g;
const TRAILING = /[.,;:!?'")\]]+$/;

/** Plain text with its http(s) addresses as links (trailing punctuation stays text). */
export function Linkified({ text }: { text: string }) {
  const parts: ReactNode[] = [];
  let last = 0;
  for (const m of text.matchAll(URL_RE)) {
    const url = m[0].replace(TRAILING, '');
    const start = m.index ?? 0;
    parts.push(text.slice(last, start));
    parts.push(
      <ExternalLink key={start} href={url}>
        {url}
      </ExternalLink>,
    );
    last = start + url.length;
  }
  parts.push(text.slice(last));
  return <>{parts}</>;
}
