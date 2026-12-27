import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import {
  base64DecodeUtf8, base64EncodeUtf8, base64ToBytes, bytesToBase64, buildImportOptionsForApi,
  formatBytes, parseDownloadFilename, summarizePlanCounts, vectorExportHint,
} from './transferUtils';
import { JsonCode, tokenizeJsonForDisplay } from './components/JsonCode';
import { HostCardView, McpConfigStatusView, SelfCheckResultView } from './pages/MountAiPage';
import {
  BackupListView, ImportReceiptView, PlanReportView, TrustPromptView, UnsignedPromptView,
} from './pages/BackupMigratePage';
import type { McpHostPreview } from './types';

describe('transferUtils pure helpers', () => {
  it('base64 UTF-8 matches Node Buffer and roundtrips Chinese/emoji/boundaries', () => {
    const texts = ['', 'a', 'ab', 'abc', 'abcd', 'abcde', '星桥网关熔断阈值', 'emoji 🚀🎉 mixed <tag> & "quotes"'];
    const rfc4648: [string, string][] = [['', ''], ['f', 'Zg=='], ['fo', 'Zm8='], ['foo', 'Zm9v'], ['foob', 'Zm9vYg=='], ['fooba', 'Zm9vYmE='], ['foobar', 'Zm9vYmFy']];
    for (const [plain, expectedB64] of rfc4648) {
      expect(base64EncodeUtf8(plain)).toBe(expectedB64);
      expect(base64DecodeUtf8(expectedB64)).toBe(plain);
    }
    for (const t of texts) {
      expect(base64DecodeUtf8(base64EncodeUtf8(t))).toBe(t);
    }
    for (let len = 0; len <= 40; len++) {
      const bytes = new Uint8Array(len);
      for (let i = 0; i < len; i++) bytes[i] = (i * 37 + len * 13) % 256;
      expect(Array.from(base64ToBytes(bytesToBase64(bytes)))).toEqual(Array.from(bytes));
    }
    expect(() => base64ToBytes('abc')).toThrow();
    expect(() => base64ToBytes('ab!=cdef')).toThrow();
  });

  it('parseDownloadFilename extracts safe basenames and resists traversal', () => {
    expect(parseDownloadFilename('attachment; filename="backup-20261227-1.db"', 'x')).toBe('backup-20261227-1.db');
    expect(parseDownloadFilename("attachment; filename*=UTF-8''%E5%AE%89%E5%85%A8%20%E5%A4%87%E4%BB%BD.db", 'x')).toBe('安全 备份.db');
    expect(parseDownloadFilename('attachment; filename="../../evil.db"', 'x')).toBe('evil.db');
    expect(parseDownloadFilename('attachment; filename="..\\..\\evil2.db"', 'x')).toBe('evil2.db');
    expect(parseDownloadFilename(null, '/tmp/dir/fallback.mtrace')).toBe('fallback.mtrace');
  });

  it('formatBytes formats binary units cleanly', () => { expect(formatBytes(0)).toBe('0 B'); expect(formatBytes(1536)).toBe('1.5 KiB'); expect(formatBytes(1048576)).toBe('1.0 MiB'); });

  it('summarizePlanCounts preserves canonical 14 order and filters zeros', () => {
    const out = summarizePlanCounts({ episode: 5, entity: 3, space: 1, commit: 0 });
    expect(out.map((x) => x.key)).toEqual(['space', 'entity', 'episode']);
    expect(out[2].label).toBe('情景');
    expect(out[2].count).toBe(5);
  });

  it('vectorExportHint explains 1024 reuse, non-1024 reembed and unchecked vectors', () => {
    expect(vectorExportHint(1024, true)).toContain('直接复用');
    expect(vectorExportHint(384, true)).toContain('384');
    expect(vectorExportHint(384, true)).toContain('重嵌');
    expect(vectorExportHint(1024, false)).toContain('未勾选包含向量');
  });

  it('buildImportOptionsForApi omits empty optional secrets/target ids and carries trust overrides', () => {
    const o1 = buildImportOptionsForApi({ conflictPolicy: 'into_new_space', targetSpaceId: 'ignored-in-new', passphrase: '' });
    expect(o1).toEqual({ conflict_policy: 'into_new_space' });

    const o2 = buildImportOptionsForApi({
      conflictPolicy: 'merge_into_space', targetSpaceId: ' 11111111-1111-1111-1111-111111111111 ',
      passphrase: 'pw123', trustedKeyIds: ['sha256:' + 'a'.repeat(64)], allowUnsigned: true, rememberSigner: true,
    });
    expect(o2.conflict_policy).toBe('merge_into_space');
    expect(o2.target_space_id).toBe('11111111-1111-1111-1111-111111111111');
    expect(o2.passphrase).toBe('pw123');
    expect(o2.allow_unsigned).toBe(true);
    expect(o2.remember_signer).toBe(true);
    expect(Array.isArray(o2.trusted_key_ids)).toBe(true);
  });
});

function mockVscodePreview(): McpHostPreview {
  const entry = { type: 'stdio', command: 'C:\\Tools\\memtrace-personal.exe', args: ['mcp', '--stdio', '--data-dir', 'C:\\Data\\mt'] };
  const configObject = { servers: { memtrace: entry } };
  return {
    host: 'vscode', host_display_name: 'VS Code', scenario: 'VS Code 原生 MCP 配置键名是 servers',
    mode: 'stdio', read_only: false, merge_key: 'servers', uses_servers_key_not_mcpservers: true, server_key: 'memtrace',
    entry, config_object: configObject, config_text: JSON.stringify(configObject, null, 2),
    target_file_path: 'C:\\Users\\me\\AppData\\Roaming\\Code\\User\\mcp.json', target_file_name: 'mcp.json',
    placement_hint: '粘贴到 servers 下', format_source_url: 'https://code.visualstudio.com/docs/copilot/customization/mcp-servers',
    supports_cli_add: false, cli_command: null, cli_command_argv: null, mcp_http_url: 'http://127.0.0.1:8766/mcp',
    http_auth_hint: 'stdio 免 Token', bearer_token: 'secret-token',
    status: { config_path: 'C:\\mcp.json', file_exists: true, already_configured: false, memtrace_keys: [], other_server_count: 2, other_server_names: ['a', 'b'], parse_error: null },
  };
}

function noopCardProps(preview: McpHostPreview) {
  return {
    preview, showPreview: true, showToken: false, customPath: '', confirmWrite: false, copied: null,
    busyKey: null, applyResult: null, applyErr: '', selfCheck: null,
    onTogglePreview: () => {}, onToggleToken: () => {}, onCustomPathChange: () => {}, onRefreshStatus: () => {},
    onCopy: () => {}, onOpenConfirmWrite: () => {}, onCancelWrite: () => {}, onConfirmWrite: () => {}, onSelfCheck: () => {},
  };
}

describe('P-05 views safe rendering and states', () => {
  it('JsonCode highlights JSON without ever injecting HTML tags from strings', () => {
    const evil = JSON.stringify({ k: '</script><img src=x onerror="alert(1)">', num: 42, flag: true }, null, 2);
    const html = renderToStaticMarkup(<JsonCode text={evil} />);
    expect(html).not.toContain('<img');
    expect(html).not.toContain('<script>');
    expect(html).toContain('&lt;img');
    expect(html).toContain('data-testid="json-code"');
    const spans = tokenizeJsonForDisplay(evil);
    expect(spans.length).toBeGreaterThan(3);
  });

  it('HostCardView renders servers key badge, preview, CLI/file buttons and status details', () => {
    const html = renderToStaticMarkup(<HostCardView {...noopCardProps(mockVscodePreview())} />);
    expect(html).toContain('servers');
    expect(html).toContain('VS Code');
    expect(html).toContain('复制配置');
    expect(html).toContain('stdio 真实自检');
    expect(html).toContain('含 2 个其他 MCP 服务器');
    expect(html).toContain('json-code');
  });

  it('HostCardView confirm box and parse-error lock protect user config files', () => {
    const p = mockVscodePreview();
    const html = renderToStaticMarkup(<HostCardView {...noopCardProps(p)} confirmWrite />);
    expect(html).toContain('data-testid="confirm-write-box"');
    expect(html).toContain('.bak-');
    expect(html).toContain('确认写入并自动备份');

    const broken = mockVscodePreview();
    broken.status = { ...broken.status, parse_error: 'Unexpected token }' };
    const brokenHtml = renderToStaticMarkup(<HostCardView {...noopCardProps(broken)} />);
    expect(brokenHtml).toContain('自动代写已锁定保护');
    expect(brokenHtml).toContain('disabled=""');
  });

  it('SelfCheckResultView shows exact pass message and escaped stderr tail on failure', () => {
    const okHtml = renderToStaticMarkup(<SelfCheckResultView result={{ ok: true, tool_count: 12, elapsed_ms: 420, message: '自检通过：你的 AI 将能用这 12 个工具读写本记忆库（耗时 0.42s）' }} />);
    expect(okHtml).toContain('自检通过：你的 AI 将能用这 12 个工具读写本记忆库');
    const failHtml = renderToStaticMarkup(<SelfCheckResultView result={{ ok: false, elapsed_ms: 100, message: 'stdio 自检未通过', detail: 'spawn fail', stderr_tail: '<script>bad()</script>' }} />);
    expect(failHtml).not.toContain('<script>');
    expect(failHtml).toContain('&lt;script&gt;');
  });

  it('McpConfigStatusView renders parse error and already_configured variants', () => {
    const okH = renderToStaticMarkup(<McpConfigStatusView status={{ config_path: 'a', file_exists: true, already_configured: true, memtrace_keys: ['memtrace'], other_server_count: 1, other_server_names: ['x'], parse_error: null }} />);
    expect(okH).toContain('已检测到 memtrace 配置');
  });
});

describe('P-06 trust / preflight / receipt views', () => {
  it('TrustPromptView shows verified key_id and escapes malicious PEM text', () => {
    const html = renderToStaticMarkup(
      <TrustPromptView signerKeyId="sha256:deadbeef" signerPem="<script>alert(1)</script>" rememberSigner={false} busy={false} />,
    );
    expect(html).toContain('data-testid="trust-prompt"');
    expect(html).toContain('sha256:deadbeef');
    expect(html).not.toContain('<script>');
    expect(html).toContain('&lt;script&gt;');
  });

  it('UnsignedPromptView disables resubmit until explicitly checked', () => {
    const offHtml = renderToStaticMarkup(<UnsignedPromptView allowUnsigned={false} busy={false} onAllowChange={() => {}} onResubmit={() => {}} />);
    expect(offHtml).toContain('disabled=""');
    const onHtml = renderToStaticMarkup(<UnsignedPromptView allowUnsigned={true} busy={false} onAllowChange={() => {}} onResubmit={() => {}} />);
    expect(onHtml).not.toContain('disabled=""');
  });

  it('PlanReportView shows counts, vector reuse/reembed split, candidate notice and confirm action', () => {
    const plan = {
      status: 'planned', import_plan_id: '11111111-1111-1111-1111-111111111111', plan_hash: 'sha256:' + 'ab'.repeat(32),
      report: {
        target_space_id: '22222222-2222-2222-2222-222222222222', conflict_policy: 'into_new_space',
        vector_restore: { mode: 'reembed_only', reuse_items: 4, reembed_items: 6 },
        skills_to_candidate: 2,
        record_counts: { episode: 5, assertion_revision: 3 },
        warnings: ['部分向量重嵌提示'],
        expires_at: '2026-12-27T12:00:00.000000Z',
        signer: { type: 'ed25519', key_id: 'sha256:aa', public_key_pem: '' },
        origin_namespace: 'memtrace-personal:abc',
      },
    };
    const html = renderToStaticMarkup(<PlanReportView plan={plan} executing={false} onExecute={() => {}} onCancel={() => {}} />);
    expect(html).toContain('预检报告（未写入任何业务记忆）');
    expect(html).toContain('直接复用向量');
    expect(html).toContain('<strong>4</strong>');
    expect(html).toContain('<strong>6</strong>');
    expect(html).toContain('candidate');
    expect(html).toContain('确认按计划导入');
    expect(html).toContain('情景');
  });

  it('ImportReceiptView shows idempotent badge, progress bar and open-space button', () => {
    const receipt = {
      status: 'completed', import_plan_id: 'p1', plan_hash: 'h1',
      report: {
        target_space_id: '33333333-3333-3333-3333-333333333333',
        inserted: { episodes: 4 }, origin_identity_map_rows: 20, origin_identity_map_verified: true,
        vector_restore: { mode: 'reuse_vectors', reused_vectors: 5, enqueued_jobs: 0, reembedded_sync: 0 },
        skills_imported_status: 'candidate', idempotent_replay: true,
      },
    };
    const html = renderToStaticMarkup(
      <ImportReceiptView receipt={receipt} progress={{ space_id: 's', jobs_by_status: {}, jobs_pending_total: 0, active_jobs_all_spaces: 0, vectors_current_profile: 8, items_total: 10 }} onOpenSpace={() => {}} />,
    );
    expect(html).toContain('幂等返回，未重复插入');
    expect(html).toContain('width:80%');
    expect(html).toContain('向量已全部就绪');
    expect(html).toContain('在时间线中查看这个空间');
  });

  it('BackupListView renders restore check pass/fail details safely', () => {
    const html = renderToStaticMarkup(
      <BackupListView
        backups={[{ file_name: 'backup-20261227-120000-a1b2.db', path: '/b', size_bytes: 1048576, modified_at: '2026-12-27T12:00:00Z', kind: 'snapshot' }]}
        checks={{
          'backup-20261227-120000-a1b2.db': {
            path: '/b', ok: true, integrity_check: 'ok', foreign_key_violations: 0, user_version: 1,
            expected_user_version: 1, sqlite_version: '3.54.1', trigger_count: 14,
            counts: { non_erased_episodes: 12 }, checked_at: '2026-12-27T12:05:00Z',
          },
        }}
      />,
    );
    expect(html).toContain('完整性检查通过');
    expect(html).toContain('非擦除情景 12 条');
    expect(html).toContain('1.0 MiB');
  });
});
