import type { ComponentProps, ReactNode } from 'react';

/** True inside the Octo app (set by its init script), where the app opens web links in the
 *  system browser from a plain navigation; Android has no new-window handler for _blank. */
function inApp(): boolean {
  return (window as { __OCTO_APP__?: boolean }).__OCTO_APP__ === true;
}

/** The address of an open web port's page for the system browser. The app's own frames show such
 *  pages too, so its guard knows this one by the ending (`OUTSIDE` in octo-desktop). */
export const outside = (url: string): string => (inApp() ? `${url.split('#')[0]}#octo-outside` : url);

export function ExternalLink({ href, children, ...rest }: { href?: string; children: ReactNode } & Pick<ComponentProps<'a'>, 'className' | 'aria-label'>) {
  return (
    <a href={href} target={inApp() ? undefined : '_blank'} rel="noopener noreferrer" {...rest}>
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
