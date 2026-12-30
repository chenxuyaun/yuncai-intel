import assert from 'node:assert/strict';
import test from 'node:test';
import { extractDraftModelLabel, pickLatestAuditByAction } from './traceHelpers.ts';

test('pickLatestAuditByAction picks highest seq_id regardless of input order', () => {
  const audits = [
    { seq_id: 5, action: 'wechat_draft_add_only', tag: 'old' },
    { seq_id: 11, action: 'wechat_draft_add_only', tag: 'new' },
    { seq_id: 12, action: 'other_action', tag: 'ignore' },
  ];
  assert.equal(pickLatestAuditByAction(audits, 'wechat_draft_add_only')?.tag, 'new');
  assert.equal(pickLatestAuditByAction([...audits].reverse(), 'wechat_draft_add_only')?.tag, 'new');
  assert.equal(pickLatestAuditByAction(audits, 'missing'), undefined);
  assert.equal(pickLatestAuditByAction(undefined, 'wechat_draft_add_only'), undefined);
});

test('extractDraftModelLabel parses provider/model safely and ignores legacy summaries', () => {
  assert.equal(
    extractDraftModelLabel('成稿 1847 字，合法引用 6，虚构引用 0 · 模型 prov-deepseek/deepseek-flash [未定价]'),
    'deepseek-flash'
  );
  assert.equal(extractDraftModelLabel('成稿 1200 字，合法引用 5，虚构引用 0'), undefined);
  assert.equal(extractDraftModelLabel(undefined), undefined);
});
