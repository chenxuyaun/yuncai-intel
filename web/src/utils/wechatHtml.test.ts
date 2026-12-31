import assert from 'node:assert/strict';
import test from 'node:test';
import { compileWeChatRichHtml, isLocalOrPrivateImageUrl, xhsTitleUnits } from './wechatHtml.ts';

test('compileWeChatRichHtml produces 100% inline-CSS HTML without class/style tags', () => {
  const md = [
    '# 测试主标题',
    '',
    '## 一、关键趋势',
    '',
    '这是一段含 **加粗重点** 和 `inline-code` 以及 [官方公告](https://example.com/news) 的正文 [E1]。',
    '',
    '> 引用摘要内容',
    '',
    '| 指标 | 数值 |',
    '|---|---|',
    '| 增速 | **42%** |',
    '',
    '![正文配图](http://127.0.0.1:8088/api/v1/runs/abc/illustrations/1)',
  ].join('\n');

  const res = compileWeChatRichHtml(md, {
    evidenceItems: [
      { ref_code: 'E1', source_title: '2026 年度报告', canonical_url: 'https://gov.example/report' },
    ],
  });
  assert.ok(res.html.startsWith('<section style="'));
  assert.ok(!res.html.includes('<style'));
  assert.ok(!res.html.includes('class='));
  assert.ok(!res.html.includes('<blockquote'));
  assert.ok(!res.html.includes('[E1]'));
  assert.ok(res.html.includes('2026 年度报告'));
  assert.ok(res.html.includes('<h1 style="'));
  assert.ok(res.html.includes('<h2 style="'));
  assert.ok(res.html.includes('<strong style="'));
  assert.ok(res.html.includes('<table style="'));
  assert.ok(res.html.includes('参考链接'));
  assert.ok(res.html.includes('https://example.com/news'));
  assert.equal(res.footnotes.length, 2);
  assert.equal(res.localImages.length, 1);
  assert.ok(res.html.includes('【配图 1：正文配图'));
  assert.ok(!res.html.includes('127.0.0.1'));
});

test('xhsTitleUnits matches Xiaohongshu CJK=1 / ASCII=0.5 rules', () => {
  assert.equal(xhsTitleUnits('AI工具'), 3);
  assert.equal(xhsTitleUnits('极简书房5法则，专注力翻倍'), 12.5);
});

test('isLocalOrPrivateImageUrl classifies local vs public URLs accurately', () => {
  assert.equal(isLocalOrPrivateImageUrl('/api/v1/runs/1/cover'), true);
  assert.equal(isLocalOrPrivateImageUrl('http://127.0.0.1:8088/api/v1/runs/1/cover'), true);
  assert.equal(isLocalOrPrivateImageUrl('http://localhost:8088/img.png'), true);
  assert.equal(isLocalOrPrivateImageUrl('https://mmbiz.qpic.cn/sz_mmbiz_png/abc/0'), false);
});
