/** Characters per block; the block goes on to the end of its line. */
const BLOCK = 10_000;

export interface TextBlock {
  text: string;
  lines: number;
}

/** Cuts a text after line ends into blocks the browser can lay out one by one. */
export function textBlocks(text: string): TextBlock[] {
  const blocks: TextBlock[] = [];
  let at = 0;
  do {
    const nl = at + BLOCK < text.length ? text.indexOf('\n', at + BLOCK) : -1;
    const end = nl < 0 ? text.length : nl + 1;
    const part = text.slice(at, end);
    const breaks = part.split('\n').length - 1;
    blocks.push({ text: part, lines: part.endsWith('\n') && end < text.length ? breaks : breaks + 1 });
    at = end;
  } while (at < text.length);
  return blocks;
}
