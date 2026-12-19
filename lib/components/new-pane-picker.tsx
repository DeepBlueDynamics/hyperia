import {profileFitsPlatform as fitsPlatform} from '../utils/native-shell';

// The interactive picker now runs inside xterm.js via PickerTuiHost
// (lib/components/picker-tui-host.ts) sharing cli/tui/screen.mjs + controller.mjs
// with `hyperia tui`. This module retains `pickerShellProfiles` for Term & host.

const isWindows =
  (typeof navigator !== 'undefined' && ['Windows', 'Win16', 'Win32', 'WinCE'].includes(navigator.platform)) ||
  process.platform === 'win32';

export const AGENT_NAMES = new Set([
  'claude code',
  'nemesis8',
  'nemesis8 danger',
  'antigravity',
  'codex',
  'opencode',
  'grok',
  'hermes',
  'pi',
  'gemini cli',
  'aider',
  'goose',
  'amp',
  'copilot cli',
  'qwen code',
  'cursor agent'
]);

/** The shells a picker offers (non-agent, platform-fit; stock before custom). */
export function pickerShellProfiles(profiles: any[]): any[] {
  return profiles
    .filter((p: any) => {
      const n = String(p?.name || '').toLowerCase();
      if (!n || AGENT_NAMES.has(n) || p.kind === 'agent') return false;
      return fitsPlatform(p, isWindows);
    })
    .sort((a: any, b: any) => (a.kind ? 1 : 0) - (b.kind ? 1 : 0));
}
