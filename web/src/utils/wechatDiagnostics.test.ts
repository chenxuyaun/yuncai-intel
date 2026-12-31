import assert from 'node:assert/strict';
import test from 'node:test';
import { diagnoseWeChatError } from './wechatDiagnostics.ts';

test('diagnoseWeChatError extracts IPv4 for 40164 IP whitelist error', () => {
  const diag = diagnoseWeChatError(
    '上游服务错误：微信未返回 access_token（errcode: 40164 / invalid ip 118.113.97.5 ipv6 ::ffff:118.113.97.5, not in whitelist rid: 6b351acb）'
  );
  assert.equal(diag.code, '40164');
  assert.equal(diag.detectedIp, '118.113.97.5');
  assert.equal(diag.recommendRichCopy, true);
  assert.ok(diag.title.includes('白名单'));
});

test('diagnoseWeChatError handles 48001 personal account restriction gracefully', () => {
  const diag = diagnoseWeChatError('微信 draft/add 报错（errcode: 48001 / api unauthorized）');
  assert.equal(diag.code, '48001');
  assert.equal(diag.detectedIp, null);
  assert.equal(diag.recommendRichCopy, true);
  assert.ok(diag.title.includes('权限'));
});

test('diagnoseWeChatError flags missing config for Settings action', () => {
  const diag = diagnoseWeChatError('未配置 WECHAT_APP_ID / WECHAT_APP_SECRET，拒绝伪造草稿箱推送成功');
  assert.equal(diag.recommendSettings, true);
  assert.equal(diag.recommendRichCopy, true);
});
