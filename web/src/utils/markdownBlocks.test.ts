import assert from 'node:assert/strict';
import test from 'node:test';
import { extractIllustrationId, splitMarkdownBlocks } from './markdownBlocks.ts';

test('splitMarkdownBlocks aligns 1:1 with domain-core structural block rules', () => {
  const md = [
    '# 主标题',
    '',
    '第一段文字保留原样。',
    '',
    '## 小节一',
    '',
    '> 引用段落',
    '> 第二行引用',
    '',
    '```rust',
    'fn main() {',
    '',
    '    println!("ok");',
    '}',
    '```',
    '',
    '第二段需要微调。',
    '',
    '![配图](http://127.0.0.1:8088/api/v1/runs/1/illustrations/01a2c76a-21e8-7755-8fb7-23affb5169cd)',
  ].join('\n');

  const blocks = splitMarkdownBlocks(md);
  assert.equal(blocks.length, 7);
  assert.deepEqual(
    blocks.map((b) => b.kind),
    ['heading', 'paragraph', 'heading', 'quote', 'code', 'paragraph', 'image']
  );
  assert.equal(blocks[5].raw, '第二段需要微调。');
});

test('extractIllustrationId parses run illustration UUID cleanly', () => {
  assert.equal(
    extractIllustrationId('http://127.0.0.1:8088/api/v1/runs/abc/illustrations/01a2c76a-21e8-7755-8fb7-23affb5169cd'),
    '01a2c76a-21e8-7755-8fb7-23affb5169cd'
  );
  assert.equal(extractIllustrationId('https://example.com/a.png'), null);
});
