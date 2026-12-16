import { invoke as tauriInvoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import type { Api } from '../types/api'

/**
 * Pure-JS RFC 1321 MD5 returning lowercase 32-char hex (replaces Node crypto.createHash('md5')).
 */
function md5(input: string): string {
  const bytes = new TextEncoder().encode(input)
  const bitLen = bytes.length * 8
  const padLen = ((56 - ((bytes.length + 1) % 64)) + 64) % 64
  const buf = new Uint8Array(bytes.length + 1 + padLen + 8)
  buf.set(bytes)
  buf[bytes.length] = 0x80
  const dv = new DataView(buf.buffer)
  dv.setUint32(buf.length - 8, bitLen >>> 0, true)
  dv.setUint32(buf.length - 4, Math.floor(bitLen / 0x100000000), true)

  const K = new Uint32Array([
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391
  ])
  const S = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21
  ]

  let a0 = 0x67452301
  let b0 = 0xefcdab89
  let c0 = 0x98badcfe
  let d0 = 0x10325476

  const M = new Uint32Array(16)
  for (let offset = 0; offset < buf.length; offset += 64) {
    for (let j = 0; j < 16; j++) M[j] = dv.getUint32(offset + j * 4, true)
    let A = a0
    let B = b0
    let C = c0
    let D = d0
    for (let i = 0; i < 64; i++) {
      let F: number
      let g: number
      if (i < 16) {
        F = (B & C) | (~B & D)
        g = i
      } else if (i < 32) {
        F = (D & B) | (~D & C)
        g = (5 * i + 1) % 16
      } else if (i < 48) {
        F = B ^ C ^ D
        g = (3 * i + 5) % 16
      } else {
        F = C ^ (B | ~D)
        g = (7 * i) % 16
      }
      const sum = (F + A + K[i] + M[g]) >>> 0
      A = D
      D = C
      C = B
      B = (B + ((sum << S[i]) | (sum >>> (32 - S[i])))) >>> 0
    }
    a0 = (a0 + A) >>> 0
    b0 = (b0 + B) >>> 0
    c0 = (c0 + C) >>> 0
    d0 = (d0 + D) >>> 0
  }

  const out = new Uint8Array(16)
  const outDv = new DataView(out.buffer)
  outDv.setUint32(0, a0, true)
  outDv.setUint32(4, b0, true)
  outDv.setUint32(8, c0, true)
  outDv.setUint32(12, d0, true)
  return Array.from(out, (b) => b.toString(16).padStart(2, '0')).join('')
}

async function invoke<T = unknown>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await tauriInvoke<T>(command, args)
  } catch (e) {
    const error = e instanceof Error ? e.message : String(e)
    return { success: false, error } as unknown as T
  }
}

function subscribe<T>(eventName: string, handler: (payload: T) => void): () => void {
  let cancelled = false
  let unlistenFn: (() => void) | null = null
  void listen<T>(eventName, (event) => {
    if (!cancelled) handler(event.payload)
  }).then((fn) => {
    if (cancelled) fn()
    else unlistenFn = fn
  })
  return () => {
    cancelled = true
    unlistenFn?.()
    unlistenFn = null
  }
}

export const tauriApi: Api = {
  md5,

  // 账号数据
  loadAccounts: () => invoke('accounts_load'),
  saveAccounts: (data) => invoke('accounts_save', { data }),
  deleteAccounts: (ids) => invoke('accounts_delete', { ids }),

  createAccountApiKey: (account, label) => invoke('accounts_create_api_key', { account, label }),
  listAccountApiKeys: (account) => invoke('accounts_list_api_keys', { account }),
  deleteAccountApiKey: (account, keyId) => invoke('accounts_delete_api_key', { account, keyId }),
  openAccountPortal: (account) => invoke('accounts_open_portal', { account }),

  getSubscriptionEntry: (account) => invoke('accounts_subscription_entry', { account }),
  createSubscriptionCheckout: (account, subscriptionType, rejectSubscribed) =>
    invoke('accounts_subscription_checkout', { account, subscriptionType, rejectSubscribed }),
  listSubscriptionPlans: (account) => invoke('accounts_subscription_plans', { account }),
  openInAppBrowser: (url, title) => invoke('app_open_in_app_browser', { url, title }),

  // Kiro API Key 管理 / 本地网关
  loadKeys: () => invoke('keys_load'),
  addKey: (key, note, region) => invoke('keys_add', { key, note, region }),
  importKeys: (text, region) => invoke('keys_import', { text, region }),
  updateKey: (id, note) => invoke('keys_update', { id, note }),
  setKeysNote: (ids, note) => invoke('keys_set_note', { ids, note }),
  setKeyGroups: (groups) => invoke('keys_set_groups', { groups }),
  setKeysGroup: (ids, groupIds) => invoke('keys_set_group', { ids, groupIds }),
  setKeysTrashed: (ids, trashed) => invoke('keys_set_trashed', { ids, trashed }),
  setKeyRegion: (id, region) => invoke('keys_set_region', { id, region }),
  deleteKey: (id) => invoke('keys_delete', { id }),
  selectKey: (id) => invoke('keys_select', { id }),
  listKeyModels: (id) => invoke('keys_models', { id }),
  listKeyModelDetails: (id) => invoke('keys_model_details', { id }),
  syncKey: (id) => invoke('keys_sync', { id }),
  syncKeyEntry: (id) => invoke('keys_sync_entry', { id }),
  getKeyGatewayStatus: () => invoke('key_gateway_status'),
  getKiroCapability: () => invoke('key_gateway_capability'),
  getKeyGatewayStats: () => invoke('key_gateway_stats'),
  resetKeyGatewayStats: (keyId) => invoke('key_gateway_stats_reset', { keyId }),
  getKeyGatewayHistory: (keyId) => invoke('key_gateway_history', { keyId }),
  inspectKeyGatewayConflict: () => invoke('key_gateway_inspect_conflict'),
  enableKeyGateway: (keyId, force) => invoke('key_gateway_enable', { keyId, force }),
  disableKeyGateway: () => invoke('key_gateway_disable'),
  configureKeyGateway: (input) => invoke('key_gateway_configure', { input }),
  onKeyGatewayChanged: (handler) => subscribe('key-gateway:changed', handler),

  // 账号操作
  verifyCredentials: (input) => invoke('accounts_verify', { input }),
  refreshAccountToken: (account) => invoke('accounts_refresh_token', { account }),
  checkAccountStatus: (account) => invoke('accounts_check_status', { account }),

  // 积分变化日志
  getUsageHistory: (accountId) => invoke('usage_history', { accountId }),
  getRecentUsage: (subjectIds) => invoke('usage_recent', { subjectIds }),
  recordUsagePoint: (accountId, usage) => invoke('usage_record', { accountId, usage }),
  clearUsageHistory: (accountId) => invoke('usage_clear_history', { accountId }),

  // 账号刷新任务日志
  listRefreshTaskLogs: () => invoke('refresh_log_list'),
  abortStaleRefreshTaskLogs: (keepIds) => invoke('refresh_log_abort_stale', { keepIds }),
  upsertRefreshTaskLog: (entry) => invoke('refresh_log_upsert', { entry }),
  clearRefreshTaskLogs: (scope) => invoke('refresh_log_clear', { scope }),

  // Kiro IDE
  readLocalKiroCredentials: () => invoke('kiro_read_local_credentials'),
  getActiveKiroToken: () => invoke('kiro_get_active_token'),
  switchAccount: (input) => invoke('kiro_switch', { input }),
  restartKiroIde: () => invoke('kiro_restart_ide'),
  logoutKiro: () => invoke('kiro_logout'),

  // 命令行版 Kiro CLI
  getKiroCliActive: () => invoke('kiro_cli_active'),
  getKiroToolsInstall: (fresh) => invoke('kiro_tools_install', { fresh: fresh === true }),
  revealKiroCliFile: (target) => invoke('kiro_cli_reveal', { target }),
  loginKiroCli: (input) => invoke('kiro_cli_login', { input }),
  logoutKiroCli: () => invoke('kiro_cli_logout'),

  // 账号测活
  listKiroModels: (input) => invoke('kiro_list_models', { input }),
  chatTest: (requestId, input) => invoke('kiro_chat_test', { requestId, input }),
  cancelChatTest: (requestId) => invoke('kiro_chat_cancel', { requestId }),
  onChatChunk: (handler) => subscribe('kiro:chat-chunk', handler),
  keyChatTest: (requestId, input) => invoke('keys_chat_test', { requestId, input }),
  cancelKeyChatTest: (requestId) => invoke('keys_chat_cancel', { requestId }),
  onKeyChatChunk: (handler) => subscribe('keys:chat-chunk', handler),

  // 在线登录
  startBuilderIdLogin: (region, privateMode) =>
    invoke('login_start_builder_id', { region, privateMode }),
  pollBuilderIdLogin: () => invoke('login_poll_builder_id'),
  startSocialLogin: (provider, privateMode) =>
    invoke('login_start_social', { provider, privateMode }),
  completeSocialLogin: (code, state) => invoke('login_complete_social', { code, state }),
  startEnterpriseLogin: (startUrl, region, privateMode) =>
    invoke('login_start_enterprise', { startUrl, region, privateMode }),
  pollEnterpriseLogin: () => invoke('login_poll_enterprise'),
  cancelLogin: () => invoke('login_cancel'),
  onSocialCallback: (handler) => subscribe('login:social-callback', handler),

  // 文件
  exportToFile: (content, filename) => invoke('file_export', { content, filename }),
  exportToXlsx: (sheet, filename) => invoke('file_export_xlsx', { sheet, filename }),
  exportToZip: (bundle, filename) => invoke('file_export_zip', { bundle, filename }),
  writeClipboard: (text) => {
    void invoke('clipboard_write', { text })
  },
  readClipboard: () => invoke('clipboard_read'),

  // 设置 / 应用
  getSettings: () => invoke('settings_get'),
  saveSettings: (patch) => invoke('settings_save', { patch }),
  getAppInfo: () => invoke('app_info'),
  checkUpdate: () => invoke('app_check_update'),
  getUpdateProgress: () => invoke('app_update_progress'),
  downloadUpdate: (version) => invoke('app_update_download', { version }),
  cancelUpdate: () => invoke('app_update_cancel'),
  installUpdate: () => invoke('app_update_install'),
  onUpdateProgress: (handler) => subscribe('update:progress', handler),

  // 常用工具：Kiro Agent 权限
  getShellAutoApproveStatus: () => invoke('tools_shell_approve_status'),
  enableShellAutoApprove: () => invoke('tools_shell_approve_enable'),
  disableShellAutoApprove: () => invoke('tools_shell_approve_disable'),
  revealShellApproveTarget: (kind) => invoke('tools_shell_approve_reveal', { kind }),

  // 常用工具：机器码
  getMachineIdStatus: () => invoke('tools_machine_id_status'),
  resetMachineId: () => invoke('tools_machine_id_reset'),
  restoreMachineId: () => invoke('tools_machine_id_restore'),
  revealMachineIdLocation: (field) => invoke('tools_machine_id_reveal', { field }),
  revealSsoCacheFile: (target) => invoke('accounts_reveal_sso_file', { target }),

  // 常用工具：网络检测
  getIpInfo: () => invoke('tools_ip_info'),
  testSite: (id) => invoke('tools_site_test', { id }),
  getOutboundDomains: () => invoke('tools_outbound_domains'),
  getOutboundEvents: (host) => invoke('tools_outbound_events', { host }),
  clearOutboundDomains: () => invoke('tools_outbound_clear'),

  // 本地反代
  getProxyState: () => invoke('proxy_state'),
  saveProxyConfig: (patch) => invoke('proxy_save_config', { patch }),
  startProxy: () => invoke('proxy_start'),
  stopProxy: () => invoke('proxy_stop'),
  clearProxyLogs: () => invoke('proxy_clear_logs'),
  resetProxyStats: () => invoke('proxy_reset_stats'),
  listProxyKeys: () => invoke('proxy_keys'),
  createProxyKey: (input) => invoke('proxy_key_create', { input }),
  updateProxyKey: (id, patch) => invoke('proxy_key_update', { id, patch }),
  deleteProxyKey: (id) => invoke('proxy_key_delete', { id }),
  setDefaultProxyKey: (id) => invoke('proxy_key_set_default', { id }),
  getProxyKeyUsage: (id) => invoke('proxy_key_usage', { id }),
  resetProxyKeyUsage: (id) => invoke('proxy_key_reset_usage', { id }),
  regenerateProxyDefaultKey: () => invoke('proxy_regenerate_default_key'),
  tryProxyEndpoint: (input) => invoke('proxy_try_endpoint', { input }),
  getProxyClientStates: (fresh) => invoke('proxy_client_states', { fresh }),
  refreshProxyModels: () => invoke('proxy_refresh_models'),
  applyProxyClient: (target) => invoke('proxy_client_apply', { target }),
  restoreProxyClient: (target) => invoke('proxy_client_restore', { target }),
  revealProxyClientFile: (target, index) => invoke('proxy_client_reveal', { target, index }),
  openProxyClient: (target) => invoke('proxy_client_open', { target }),
  pickProxyClientPath: (target) => invoke('proxy_client_pick_path', { target }),
  clearProxyClientPath: (target) => invoke('proxy_client_clear_path', { target }),
  getKiroCliEnv: () => invoke('kiro_cli_env_status'),
  writeKiroCliEnv: (key) => invoke('kiro_cli_env_write', { key }),
  removeKiroCliEnv: () => invoke('kiro_cli_env_remove'),
  onProxyClientProgress: (cb) => subscribe('proxy:client-progress', cb),
  onProxyStatus: (cb) => subscribe('proxy:status', cb),
  onProxyLog: (cb) => subscribe('proxy:log', cb),

  // 系统日志
  queryLogs: (query) => invoke('log_query', { query }),
  clearLogs: () => invoke('log_clear'),
  exportLogs: (query) => invoke('log_export', { query }),
  onLogAppended: (handler) => subscribe('log:appended', handler),

  openExternal: (url, privateMode) => invoke('app_open_external', { url, privateMode }),
  showPath: (target) => invoke('app_show_path', { target }),

  // 数据管理
  exportAllData: () => invoke('data_export'),
  pickImportData: () => invoke('data_import_pick'),
  applyImportData: () => invoke('data_import_apply'),
  resetAllData: () => invoke('data_reset'),
  getBackupStatus: () => invoke('backup_status'),
  runBackupNow: () => invoke('backup_run'),
  onBackupStatus: (handler) => subscribe('backup:status', handler),

  // 托盘
  syncTray: (snapshot) => invoke('tray_sync', { snapshot }),
  onTrayAction: (handler) => subscribe('tray:action', handler),

  // 协议路由
  onAppNavigate: (handler) => subscribe('app:navigate', handler),

  // 主动续期
  onProactiveRenewal: (handler) => subscribe('proactive-renewal:done', handler),

  // 退出 / 关闭确认
  quitApp: () => invoke('app_quit'),
  onConfirmQuit: (handler) => subscribe('app:confirm-quit', () => handler()),
  onConfirmClose: (handler) => subscribe('app:confirm-close', () => handler()),
  closeWindowChoice: (choice) => invoke('app_close_choice', { choice })
}

export function installTauriApi(): void {
  if (typeof window !== 'undefined' && !window.api) {
    window.api = tauriApi
  }
}
