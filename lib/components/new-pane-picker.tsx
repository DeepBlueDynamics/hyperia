import React from 'react';

import rpc from '../rpc';
import {isPowerShell, pickNativeShell, profileFitsPlatform as fitsPlatform} from '../utils/native-shell';
import {LS_LAST_SHELL, reportLastUsedShell, resolvePickerShell} from '../utils/picker-shell';

import GhostCanvas from './ghost-canvas';
import UrlPicker from './url-picker';

import './new-pane-picker.css';

const isWindows = ['Windows', 'Win16', 'Win32', 'WinCE'].includes(navigator.platform) || process.platform === 'win32';

const profileFitsPlatform = (p: any): boolean => fitsPlatform(p, isWindows);

const AGENT_NAMES = new Set([
  'claude code',
  'nemesis8',
  'nemesis8 danger',
  'antigravity',
  'codex',
  'opencode',
  'grok',
  'hermes',
  'pi'
]);

const PROVIDER_LABELS: Record<string, string> = {
  anthropic: 'Anthropic',
  openai: 'OpenAI',
  gemini: 'Gemini',
  grok: 'Grok',
  ollama: 'Ollama'
};

const formatProvider = (p?: string): string => {
  const key = (p || '').trim().toLowerCase();
  if (!key || key === 'none') return '';
  return PROVIDER_LABELS[key] || key.charAt(0).toUpperCase() + key.slice(1);
};

interface InstallEntry {
  name: string;
  unix?: string;
  win?: string;
  note?: string;
  configure?: boolean;
}

const INSTALL_CATALOG: InstallEntry[] = [
  {
    name: 'Hyperia',
    note: "Hyperia's built-in Ghost assistant — configure provider & model to enable.",
    configure: true
  },
  {
    name: 'Nemesis8',
    unix: 'curl -fsSL https://deepbluedynamics.com/nemesis8/install.sh | sh',
    win: 'irm https://deepbluedynamics.com/nemesis8/install.ps1 | iex'
  },
  {
    name: 'Claude Code',
    unix: 'npm install -g @anthropic-ai/claude-code',
    win: 'npm install -g @anthropic-ai/claude-code'
  },
  {
    name: 'Antigravity',
    note: "Installs via Google's official Antigravity CLI installer (provides the `agy` binary)."
  },
  {name: 'Codex', unix: 'npm install -g @openai/codex', win: 'npm install -g @openai/codex'},
  {name: 'OpenCode', unix: 'npm install -g opencode-ai', win: 'npm install -g opencode-ai'},
  {
    name: 'Grok',
    unix: 'curl -fsSL https://x.ai/cli/install.sh | sh',
    note: 'macOS/Linux installer — on Windows run it inside WSL.'
  },
  {
    name: 'Hermes',
    unix: 'curl -fsSL https://raw.githubusercontent.com/NousResearch/hermes-agent/main/scripts/install.sh | sh',
    note: 'macOS/Linux installer — on Windows run it inside WSL.'
  },
  {
    name: 'Pi',
    unix: 'npm install -g @earendil-works/pi-coding-agent --ignore-scripts',
    win: 'npm install -g @earendil-works/pi-coding-agent --ignore-scripts'
  }
];

const LS_DEFAULT_SHELL = LS_LAST_SHELL;
const LS_DEFAULT_AGENT = 'hyperia.picker.defaultAgent';
const LS_DEFAULT_SESSION = 'hyperia.picker.defaultSession';
const LS_GHOST_MOTION = 'hyperia.picker.ghostMotion';

const readStoredDefault = (key: string): string | undefined => {
  try {
    return window.localStorage.getItem(key) || undefined;
  } catch {
    return undefined;
  }
};
const writeStoredDefault = (key: string, value: string) => {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    /* storage unavailable */
  }
};

const readStoredMotion = (): boolean => {
  try {
    const saved = window.localStorage.getItem(LS_GHOST_MOTION);
    if (saved === '0' || saved === 'false') return false;
    if (saved === '1' || saved === 'true') return true;
  } catch {
    /* storage unavailable */
  }
  try {
    if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return false;
  } catch {
    /* matchMedia unavailable */
  }
  return true;
};

const PUBLISHED_VERSION_URL = 'https://deepbluedynamics.com/api/hyperia/version';
const DEFAULT_INSTALL_SH = 'https://deepbluedynamics.com/hyperia/install.sh';
const DEFAULT_INSTALL_PS1 = 'https://deepbluedynamics.com/hyperia/install.ps1';

const updateCommandFor = (
  nativeIsPowerShell: boolean,
  installPs1 = DEFAULT_INSTALL_PS1,
  installSh = DEFAULT_INSTALL_SH
): string =>
  isWindows
    ? nativeIsPowerShell
      ? `irm ${installPs1} | iex`
      : `powershell -c "irm ${installPs1} | iex"`
    : `curl -fsSL ${installSh} | sh`;

const normalizeVersion = (v?: string): string => (v || '').trim().replace(/^v/i, '');

const compareSemver = (running: string, latest: string): number => {
  const left = running.split('.').map((n) => parseInt(n, 10) || 0);
  const right = latest.split('.').map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < 3; i++) {
    const diff = (right[i] || 0) - (left[i] || 0);
    if (diff !== 0) return diff;
  }
  return 0;
};

const agentIconClass = (name: string): {icon: string; style?: React.CSSProperties} => {
  const n = name.toLowerCase().replace(/^install /, '');
  if (n === 'hyperia') return {icon: 'ti ti-ghost', style: {color: 'var(--info-text)'}};
  if (n === 'claude code') return {icon: 'ti ti-sparkles', style: {color: 'var(--info-text)'}};
  if (n === 'antigravity') return {icon: 'ti ti-rocket', style: {color: 'var(--info-text)'}};
  if (n === 'nemesis8') return {icon: 'ti ti-robot', style: {color: 'var(--danger-text)'}};
  if (n === 'nemesis8 danger') return {icon: 'ti ti-shield-off', style: {color: 'var(--danger-text)'}};
  if (n === 'codex' || n === 'opencode') return {icon: 'ti ti-code', style: {color: 'var(--info-text)'}};
  if (n === 'grok') return {icon: 'ti ti-planet', style: {color: 'var(--info-text)'}};
  if (n === 'hermes') return {icon: 'ti ti-feather', style: {color: 'var(--info-text)'}};
  if (n === 'pi') return {icon: 'ti ti-math-pi', style: {color: 'var(--info-text)'}};
  return {icon: 'ti ti-robot'};
};

const shellIconClass = (name: string): string => {
  const n = name.toLowerCase();
  if (n.includes('powershell') || n.includes('pwsh')) return 'ti ti-terminal-2';
  if (n.includes('wsl') || n.includes('ubuntu') || n.includes('debian')) return 'ti ti-brand-debian';
  if (n.includes('bash') || n.includes('git')) return 'ti ti-brand-git';
  if (n.includes('cmd') || n.includes('command')) return 'ti ti-terminal';
  if (n.includes('azure') || n.includes('cloud')) return 'ti ti-cloud';
  return 'ti ti-terminal-2';
};

const capitalize = (s: string): string => (s ? s.charAt(0).toUpperCase() + s.slice(1) : s);

// ---------------------------------------------------------------------------
// InlineCombobox: type-to-filter text input backed by a dropdown list.
// ---------------------------------------------------------------------------

interface ComboItem {
  key: string;
  label: string;
  iconClass?: string;
  iconStyle?: React.CSSProperties;
  onSelect: () => void;
  onEdit?: () => void;
  onConfigure?: () => void;
  onDelete?: () => void;
}

interface ComboboxProps {
  label: string;
  leadingIcon: string;
  items: ComboItem[];
  defaultText: string;
  placeholder: string;
  addLabel?: string;
  createLabel?: string;
  onAdd?: () => void;
  isGlimmerActive?: boolean;
  keyHint?: string;
  keyHintTitle?: string;
}

interface ComboboxState {
  text: string;
  open: boolean;
  dirty: boolean;
  focusedIndex: number;
  armedDeleteKey: string | null;
}

type ComboRow = {type: 'add'} | {type: 'item'; item: ComboItem} | {type: 'create'};

class InlineCombobox extends React.Component<ComboboxProps, ComboboxState> {
  inputRef = React.createRef<HTMLInputElement>();
  state: ComboboxState = {
    text: this.props.defaultText,
    open: false,
    dirty: false,
    focusedIndex: -1,
    armedDeleteKey: null
  };

  componentDidUpdate(prev: ComboboxProps) {
    if (prev.defaultText !== this.props.defaultText && !this.state.open) {
      this.setState({text: this.props.defaultText});
    }
  }

  private filteredItems(): ComboItem[] {
    const q = this.state.text.trim().toLowerCase();
    if (!this.state.dirty || !q) return this.props.items;
    return this.props.items.filter((it) => it.label.toLowerCase().includes(q) || it.key.toLowerCase().includes(q));
  }

  private showCreate(): boolean {
    return (
      !!this.props.createLabel && this.state.dirty && this.state.text.trim() !== '' && this.filteredItems().length === 0
    );
  }

  private rows(): ComboRow[] {
    const rows: ComboRow[] = this.props.addLabel ? [{type: 'add'}] : [];
    for (const item of this.filteredItems()) rows.push({type: 'item', item});
    if (this.showCreate()) rows.push({type: 'create'});
    return rows;
  }

  private close = () =>
    this.setState({open: false, dirty: false, focusedIndex: -1, armedDeleteKey: null, text: this.props.defaultText});

  private commitText = () => {
    const q = this.state.text.trim().toLowerCase();
    if (q) {
      const exact = this.props.items.find((it) => it.label.toLowerCase() === q || it.key.toLowerCase() === q);
      if (exact) {
        this.close();
        exact.onSelect();
        return;
      }
      const match = this.props.items.find(
        (it) => it.label.toLowerCase().includes(q) || it.key.toLowerCase().includes(q)
      );
      if (match) {
        this.close();
        match.onSelect();
        return;
      }
    }
    this.close();
    this.props.onAdd?.();
  };

  private commitRow = (row: ComboRow) => {
    this.close();
    if (row.type === 'item') row.item.onSelect();
    else this.props.onAdd?.();
  };

  private commit = () => {
    const rows = this.rows();
    const {focusedIndex} = this.state;
    if (focusedIndex >= 0 && focusedIndex < rows.length) this.commitRow(rows[focusedIndex]);
    else this.commitText();
  };

  render() {
    const {label, leadingIcon, addLabel, createLabel, placeholder, keyHint, keyHintTitle} = this.props;
    const rows = this.rows();
    const {text, open, focusedIndex} = this.state;

    return (
      <div className="hy-picker-row">
        <div className="hy-picker-label" title={keyHintTitle}>
          <span>{label}</span>
        </div>

        <div className="hy-picker-boxCol hy-picker-boxCol--anchor">
          <div className="hy-picker-box">
            <i className={`${leadingIcon} hy-picker-leadIcon`} aria-hidden="true" />
            <input
              ref={this.inputRef}
              type="text"
              value={text}
              placeholder={placeholder}
              onFocus={(e) => {
                e.target.select();
                this.setState({open: true, dirty: false, focusedIndex: -1});
              }}
              onBlur={() => this.close()}
              onChange={(e) => this.setState({text: e.target.value, open: true, dirty: true, focusedIndex: -1})}
              onContextMenu={(e) => {
                e.preventDefault();
                e.stopPropagation();
              }}
              onKeyDown={(e) => {
                if (e.key === 'ArrowDown') {
                  e.preventDefault();
                  this.setState({open: true, focusedIndex: Math.min(focusedIndex + 1, rows.length - 1)});
                } else if (e.key === 'ArrowUp') {
                  e.preventDefault();
                  this.setState({focusedIndex: Math.max(focusedIndex - 1, -1)});
                } else if (e.key === 'Enter') {
                  e.preventDefault();
                  e.stopPropagation();
                  this.commit();
                } else if (e.key === 'Escape') {
                  e.preventDefault();
                  this.close();
                  this.inputRef.current?.blur();
                }
              }}
              className="hy-picker-input"
            />
            <span
              onMouseDown={(e) => {
                e.preventDefault();
                e.stopPropagation();
              }}
              onClick={() => this.commit()}
              className="hy-picker-badge"
            >
              {keyHint ? `[${keyHint}]` : 'enter'}
            </span>
          </div>

          {open && rows.length > 0 && (
            <div className="hy-picker-dropdown">
              <div className="hy-picker-dropScroll">
                {rows.map((row, i) => {
                  const isFocused = i === focusedIndex;

                  if (row.type === 'add' || row.type === 'create') {
                    const isAdd = row.type === 'add';
                    return (
                      <div
                        key={isAdd ? '__add' : '__create'}
                        onMouseDown={(ev) => {
                          ev.preventDefault();
                          this.commitRow(row);
                        }}
                        onMouseEnter={() => this.setState({focusedIndex: i})}
                        className={`hy-picker-opt${isFocused ? ' hy-picker-opt--focused' : ''}`}
                      >
                        <i
                          className={`${isAdd ? 'ti ti-plus' : 'ti ti-sparkles'} hy-picker-optIcon hy-picker-info`}
                          aria-hidden="true"
                        />
                        <span className="hy-picker-optText hy-picker-info">
                          {isAdd ? addLabel : `${createLabel} “${text.trim()}”`}
                        </span>
                      </div>
                    );
                  }

                  const it = row.item;
                  return (
                    <div
                      key={it.key}
                      onMouseDown={(ev) => {
                        if (ev.button !== 0) return;
                        ev.preventDefault();
                        this.commitRow(row);
                      }}
                      onMouseEnter={() => this.setState({focusedIndex: i})}
                      onContextMenu={(ev) => {
                        ev.preventDefault();
                        ev.stopPropagation();
                      }}
                      className={`hy-picker-opt${isFocused ? ' hy-picker-opt--focused' : ''}`}
                    >
                      <i
                        className={`${it.iconClass || 'ti ti-terminal-2'} hy-picker-optIcon`}
                        style={it.iconStyle}
                        aria-hidden="true"
                      />
                      <span className="hy-picker-optText">{it.label}</span>
                      {it.onEdit && (
                        <i
                          className="ti ti-settings hy-picker-gear"
                          title="Edit"
                          onMouseDown={(ev) => {
                            if (ev.button !== 0) return;
                            ev.preventDefault();
                            ev.stopPropagation();
                            this.close();
                            it.onEdit!();
                          }}
                          aria-hidden="true"
                        />
                      )}
                      {it.onConfigure && (
                        <i
                          className="ti ti-settings hy-picker-gear"
                          title="Configure"
                          onMouseDown={(ev) => {
                            if (ev.button !== 0) return;
                            ev.preventDefault();
                            ev.stopPropagation();
                            this.close();
                            it.onConfigure!();
                          }}
                          aria-hidden="true"
                        />
                      )}
                      {it.onDelete &&
                        (this.state.armedDeleteKey === it.key ? (
                          <span
                            title="Click again to delete"
                            onMouseDown={(ev) => {
                              if (ev.button !== 0) return;
                              ev.preventDefault();
                              ev.stopPropagation();
                              this.setState({armedDeleteKey: null});
                              it.onDelete!();
                            }}
                            className="hy-picker-delConfirm"
                          >
                            Delete?
                          </span>
                        ) : (
                          <i
                            className="ti ti-trash hy-picker-trash"
                            title="Delete this saved tab"
                            onMouseDown={(ev) => {
                              if (ev.button !== 0) return;
                              ev.preventDefault();
                              ev.stopPropagation();
                              this.setState({armedDeleteKey: it.key});
                            }}
                            aria-hidden="true"
                          />
                        ))}
                    </div>
                  );
                })}
              </div>
            </div>
          )}
        </div>
      </div>
    );
  }
}

// ---------------------------------------------------------------------------
// Ghost chat transcript types
// ---------------------------------------------------------------------------

interface GhostMessage {
  kind: 'user' | 'tool' | 'assistant' | 'error' | 'info';
  text: string;
}

interface GhostWidget {
  id: string;
  kind: 'picker' | 'button' | 'input' | 'unsupported';
  prompt?: string;
  label?: string;
  hint?: string;
  inputKind?: string;
  options?: Array<{label?: string; value: string}>;
  sending?: boolean;
}

const SPINNER_FRAMES = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

// ---------------------------------------------------------------------------

export interface NewPanePickerProps {
  profiles?: any[];
  defaultProfile?: string;
  groupUid: string;
  uid: string;
  sessionCwd?: string;
  cwd?: string;
  setWebPaneUrl?: (groupUid: string, url: string) => void;

  urlInput?: string;
  urlError?: string;
  pickerZoom: number;
  isGlimmerActive?: boolean;

  hotkeysEnabled?: boolean;
  onActivate?: () => void;

  onUrlChange: (value: string) => void;
  onSubmitUrl: (url?: string) => void;
  onTriggerGlimmer: () => void;
  onOpenCustomModal: (kind: 'shell' | 'agent') => void;
  onEditProfile: (kind: 'shell' | 'agent', profile: any) => void;
}

interface NewPanePickerState {
  lastUsedShell?: string;
  lastUsedAgent?: string;
  lastUsedSession?: string;
  view: 'main' | 'chat' | 'install';
  copiedInstall?: string;
  hyperiaConfigured?: boolean;
  ghostProvider?: string;
  ghostModel?: string;
  ghostState?: string;
  savedWorkspaces?: Array<{name: string; savedAt: string; panes: number; webPanes: number}>;

  // On-demand read-only update check
  checkingUpdate?: boolean;
  updateSummary?: string;
  updateAvailable?: boolean;
  updateInstallPs1?: string;
  updateInstallSh?: string;

  // Unified Ghost TUI state
  motion: boolean;
  chatInput: string;
  chatHistory: GhostMessage[];
  chatBusy: boolean;
  chatNotice?: string;
  widget: GhostWidget | null;
  widgetInput: string;
  spinnerTick: number;
}

/** The shells a picker offers (non-agent, platform-fit; stock before custom). */
export function pickerShellProfiles(profiles: any[]): any[] {
  return profiles
    .filter((p: any) => {
      const n = String(p?.name || '').toLowerCase();
      if (!n || AGENT_NAMES.has(n) || p.kind === 'agent') return false;
      return profileFitsPlatform(p);
    })
    .sort((a: any, b: any) => (a.kind ? 1 : 0) - (b.kind ? 1 : 0));
}

export class NewPanePicker extends React.Component<NewPanePickerProps, NewPanePickerState> {
  state: NewPanePickerState = {
    lastUsedShell: readStoredDefault(LS_DEFAULT_SHELL),
    lastUsedAgent: readStoredDefault(LS_DEFAULT_AGENT),
    lastUsedSession: readStoredDefault(LS_DEFAULT_SESSION),
    view: 'main',
    motion: readStoredMotion(),
    chatInput: '',
    chatHistory: [],
    chatBusy: false,
    widget: null,
    widgetInput: '',
    spinnerTick: 0
  };

  private rootRef = React.createRef<HTMLDivElement>();
  private chatInputRef = React.createRef<HTMLInputElement>();
  private transcriptRef = React.createRef<HTMLDivElement>();
  private focusTimer: ReturnType<typeof setTimeout> | undefined;
  private spinnerTimer: ReturnType<typeof setInterval> | undefined;
  private activeAbort: AbortController | null = null;
  private pastPrompts: string[] = [];
  private recallIndex = 0;
  private recallDraft = '';
  private unmounted = false;
  private onWsList?: (payload: {rows: NewPanePickerState['savedWorkspaces']}) => void;

  private sidecarOrigin = (): string => `http://localhost:${process.env.HYPERIA_PORT || '9800'}`;

  componentDidMount() {
    this.unmounted = false;
    void this.refreshGhostStatus();

    this.onWsList = ({rows}) => this.setState({savedWorkspaces: rows || []});
    rpc.on('tab workspaces list', this.onWsList);
    try {
      rpc.emit('list tab workspaces');
    } catch {
      /* rpc not ready yet */
    }

    window.addEventListener('keydown', this.handleHotkey);

    this.focusTimer = setTimeout(() => {
      const el = this.rootRef.current;
      if (!el) return;
      const active = document.activeElement as HTMLElement | null;
      if (active && active !== el && el.contains(active)) return;
      el.focus({preventScroll: true});
    }, 70);
  }

  componentDidUpdate(prevProps: NewPanePickerProps, prevState: NewPanePickerState) {
    if (prevProps.profiles !== this.props.profiles) {
      const shell = readStoredDefault(LS_DEFAULT_SHELL);
      const agent = readStoredDefault(LS_DEFAULT_AGENT);
      this.setState((s) => ({
        lastUsedShell: shell || s.lastUsedShell,
        lastUsedAgent: agent || s.lastUsedAgent
      }));
    }
    if (
      this.state.view === 'chat' &&
      (prevState.chatHistory !== this.state.chatHistory || prevState.widget !== this.state.widget)
    ) {
      const box = this.transcriptRef.current;
      if (box) box.scrollTop = box.scrollHeight;
    }
    if (!prevState.chatBusy && this.state.chatBusy) {
      this.spinnerTimer = setInterval(() => {
        if (!this.unmounted) this.setState((s) => ({spinnerTick: (s.spinnerTick + 1) % SPINNER_FRAMES.length}));
      }, 100);
    } else if (prevState.chatBusy && !this.state.chatBusy) {
      if (this.spinnerTimer) {
        clearInterval(this.spinnerTimer);
        this.spinnerTimer = undefined;
      }
    }
  }

  componentWillUnmount() {
    this.unmounted = true;
    window.removeEventListener('keydown', this.handleHotkey);
    if (this.focusTimer) clearTimeout(this.focusTimer);
    if (this.spinnerTimer) clearInterval(this.spinnerTimer);
    if (this.activeAbort) {
      this.activeAbort.abort();
      this.activeAbort = null;
    }
    if (this.onWsList) rpc.removeListener('tab workspaces list', this.onWsList);
  }

  private refreshGhostStatus = async () => {
    const origin = this.sidecarOrigin();
    try {
      const [cfgRes, dbgRes] = await Promise.all([
        fetch(`${origin}/api/agent/config`)
          .then((r) => (r.ok ? r.json() : null))
          .catch(() => null),
        fetch(`${origin}/api/ghost/debug`)
          .then((r) => (r.ok ? r.json() : null))
          .catch(() => null)
      ]);
      if (this.unmounted) return;
      const provider = String(dbgRes?.provider || cfgRes?.provider || '').trim();
      const model = String(dbgRes?.model || cfgRes?.model || '').trim();
      this.setState({
        hyperiaConfigured: Boolean(cfgRes?.configured || (provider && provider !== 'none' && model)),
        ghostProvider: provider,
        ghostModel: model,
        ghostState: dbgRes?.state || 'idle'
      });
    } catch {
      /* sidecar unavailable */
    }
  };

  private toggleMotion = () => {
    this.setState((s) => {
      const next = !s.motion;
      writeStoredDefault(LS_GHOST_MOTION, next ? '1' : '0');
      return {motion: next};
    });
  };

  private enterChat = (focusInput = true) => {
    this.setState({view: 'chat'}, () => {
      if (focusInput) {
        requestAnimationFrame(() => this.chatInputRef.current?.focus());
      }
    });
  };

  private returnToPicker = () => {
    this.setState({view: 'main'}, () => {
      requestAnimationFrame(() => this.rootRef.current?.focus({preventScroll: true}));
    });
  };

  private handleHotkey = (e: KeyboardEvent) => {
    if (!this.props.hotkeysEnabled) return;
    if (e.key === 'F2' && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      e.stopPropagation();
      this.toggleMotion();
      return;
    }
    if (this.state.view === 'install') {
      if (e.key === 'Escape') {
        e.preventDefault();
        this.returnToPicker();
      }
      return;
    }
    if (this.state.view === 'chat') {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        if (this.state.widget) {
          void this.submitWidgetResponse(true);
        } else if (this.state.chatBusy) {
          void this.stopGhost();
        } else {
          this.returnToPicker();
        }
      }
      return;
    }

    if (e.ctrlKey || e.metaKey || e.altKey || e.repeat) return;
    const target = e.target as HTMLElement | null;
    if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)) return;

    if (e.key === 'Tab') {
      e.preventDefault();
      e.stopPropagation();
      this.enterChat(true);
      return;
    }

    const key = e.key.toLowerCase();
    if (key === 'w') {
      e.preventDefault();
      e.stopPropagation();
      this.openGuidePane();
    } else if (key === 's') {
      e.preventDefault();
      e.stopPropagation();
      this.launchDefaultShell();
    } else if (key === 'a') {
      e.preventDefault();
      e.stopPropagation();
      this.launchDefaultAgent();
    } else if (key === 'r') {
      e.preventDefault();
      e.stopPropagation();
      this.launchDefaultSession();
    } else if (key === 'd') {
      e.preventDefault();
      e.stopPropagation();
      this.openDashboardPane();
    } else if (key === 'c') {
      e.preventDefault();
      e.stopPropagation();
      this.openAgentConfig();
    } else if (key === 'u') {
      e.preventDefault();
      e.stopPropagation();
      void this.checkForUpdates();
    }
  };

  private openGuidePane = () => {
    const {groupUid, uid, setWebPaneUrl} = this.props;
    if (!setWebPaneUrl || !groupUid) return;
    rpc.emit('exit', {uid});
    setWebPaneUrl(groupUid, `${this.sidecarOrigin()}/guide`);
  };

  private launchDefaultShell = () => {
    const item = this.resolveDefaultShell(this.buildShellItems());
    item?.onSelect();
  };

  private launchDefaultAgent = () => {
    const items = this.buildAgentItems();
    const remembered = this.state.lastUsedAgent && items.find((i) => i.key === this.state.lastUsedAgent);
    if (remembered) remembered.onSelect();
    else this.launchHyperiaGhost();
  };

  private launchDefaultSession = () => {
    const item = this.resolveDefaultSession(this.buildSessionItems());
    item?.onSelect();
  };

  private openAgentConfig = () => {
    const {groupUid, uid, setWebPaneUrl} = this.props;
    if (!setWebPaneUrl || !groupUid) return;
    rpc.emit('exit', {uid});
    setWebPaneUrl(groupUid, `${this.sidecarOrigin()}/agent/config`);
  };

  private newWithProfile = (profile: string) => {
    const {groupUid, uid, sessionCwd, cwd} = this.props;
    rpc.emit('new', {
      isNewGroup: false,
      cwd: sessionCwd || cwd,
      activeUid: uid,
      profile,
      groupUid
    });
  };

  private launchShell = (name: string) => {
    this.setState({lastUsedShell: name});
    writeStoredDefault(LS_DEFAULT_SHELL, name);
    reportLastUsedShell(name);
    this.newWithProfile(name);
  };

  private launchAgent = (name: string) => {
    this.setState({lastUsedAgent: name});
    writeStoredDefault(LS_DEFAULT_AGENT, name);
    this.newWithProfile(name);
  };

  private restoreSession = (name: string) => {
    this.setState({lastUsedSession: name});
    writeStoredDefault(LS_DEFAULT_SESSION, name);
    try {
      rpc.emit('restore tab workspace', {name});
    } catch {
      /* rpc not ready yet */
    }
  };

  private deleteSession = (name: string) => {
    try {
      rpc.emit('delete tab workspace', {name});
    } catch {
      /* rpc not ready yet */
    }
    if (readStoredDefault(LS_DEFAULT_SESSION) === name) {
      writeStoredDefault(LS_DEFAULT_SESSION, '');
      this.setState({lastUsedSession: undefined});
    }
  };

  private openDashboardPane = () => {
    const {groupUid, uid, setWebPaneUrl} = this.props;
    if (!setWebPaneUrl || !groupUid) return;
    rpc.emit('exit', {uid});
    setWebPaneUrl(groupUid, `${this.sidecarOrigin()}/dashboard`);
  };

  // Picking Hyperia from New Agent enters the unified inline Ghost TUI right here.
  private launchHyperiaGhost = () => {
    this.setState({lastUsedAgent: 'Hyperia'});
    writeStoredDefault(LS_DEFAULT_AGENT, 'Hyperia');
    this.enterChat(true);
  };

  private openInstallShell = (command: string) => {
    const {groupUid, uid, sessionCwd, cwd} = this.props;
    const native = this.nativeShell();
    rpc.emit('new', {
      isNewGroup: false,
      cwd: sessionCwd || cwd,
      activeUid: uid,
      groupUid,
      ...(native ? {profile: native.name} : {}),
      prefillCommand: command
    } as any);
  };

  private nativeShell = () => {
    let loginShell = '';
    try {
      // eslint-disable-next-line @typescript-eslint/no-var-requires
      loginShell = (require('os').userInfo().shell as string) || '';
    } catch {
      /* not available on Windows */
    }
    return pickNativeShell((this.props as any).profiles || [], isWindows, loginShell);
  };

  private updateCommand = () =>
    updateCommandFor(
      isPowerShell(this.nativeShell()),
      this.state.updateInstallPs1 || DEFAULT_INSTALL_PS1,
      this.state.updateInstallSh || DEFAULT_INSTALL_SH
    );

  // On-demand, read-only update check against deepbluedynamics.com/api/hyperia/version.
  private checkForUpdates = async () => {
    if (this.state.checkingUpdate) return;
    this.setState({checkingUpdate: true, updateSummary: 'Checking versions…', updateAvailable: false});
    try {
      const origin = this.sidecarOrigin();
      const [statusRes, pubRes] = await Promise.all([
        fetch(`${origin}/api/status`, {cache: 'no-store'}),
        fetch(PUBLISHED_VERSION_URL, {cache: 'no-store', credentials: 'omit'})
      ]);
      if (!statusRes.ok) throw new Error(`Hyperia status returned HTTP ${statusRes.status}`);
      if (!pubRes.ok) throw new Error(`Release service returned HTTP ${pubRes.status}`);
      const statusJson = await statusRes.json();
      const running = normalizeVersion(statusJson?.version);
      const pubText = (await pubRes.text()).trim();
      let latestRaw = pubText;
      let installPs1 = DEFAULT_INSTALL_PS1;
      let installSh = DEFAULT_INSTALL_SH;
      try {
        const pubJson = JSON.parse(pubText);
        if (pubJson && typeof pubJson === 'object') {
          latestRaw = String(pubJson.version || pubJson.tag_name || '');
          if (typeof pubJson.install_ps1 === 'string' && pubJson.install_ps1.startsWith('https://')) {
            installPs1 = pubJson.install_ps1;
          }
          if (typeof pubJson.install_sh === 'string' && pubJson.install_sh.startsWith('https://')) {
            installSh = pubJson.install_sh;
          }
        }
      } catch {
        /* plain text */
      }
      const latest = normalizeVersion(latestRaw);
      if (!/^\d+\.\d+(\.\d+)?$/.test(running) || !/^\d+\.\d+(\.\d+)?$/.test(latest)) {
        throw new Error('Invalid version format.');
      }
      const delta = compareSemver(running, latest);
      const summary =
        delta === 0
          ? `Hyperia v${running} is up to date.`
          : delta < 0
            ? `Hyperia v${running} is ahead of published v${latest}.`
            : `Hyperia v${running} installed · v${latest} available.`;
      if (!this.unmounted) {
        this.setState({
          updateSummary: summary,
          updateAvailable: delta > 0,
          updateInstallPs1: installPs1,
          updateInstallSh: installSh
        });
      }
    } catch (err: any) {
      if (!this.unmounted) {
        this.setState({
          updateSummary: err?.message ? `Update check failed: ${err.message}` : 'Could not check versions.',
          updateAvailable: false
        });
      }
    } finally {
      if (!this.unmounted) this.setState({checkingUpdate: false});
    }
  };

  private copyInstall = (command: string) => {
    try {
      void navigator.clipboard.writeText(command);
    } catch {
      /* clipboard unavailable */
    }
    this.setState({copiedInstall: command});
    setTimeout(() => {
      if (!this.unmounted && this.state.copiedInstall === command) {
        this.setState({copiedInstall: undefined});
      }
    }, 1200);
  };

  // --- Ghost inline SSE chat (supports ALL configured Hyperia providers) ---

  private appendMessage = (msg: GhostMessage) => {
    this.setState((s) => ({chatHistory: [...s.chatHistory, msg].slice(-160)}));
  };

  private appendAssistantDelta = (delta: string) => {
    if (!delta) return;
    this.setState((s) => {
      const next = [...s.chatHistory];
      const last = next[next.length - 1];
      if (last && last.kind === 'assistant') {
        next[next.length - 1] = {kind: 'assistant', text: (last.text + delta).slice(-64000)};
      } else {
        next.push({kind: 'assistant', text: delta});
      }
      return {chatHistory: next.slice(-160)};
    });
  };

  private sendChatMessage = async () => {
    const message = this.state.chatInput.trim();
    if (!message || this.state.chatBusy) return;

    this.pastPrompts.push(message);
    if (this.pastPrompts.length > 75) this.pastPrompts.shift();
    this.recallIndex = this.pastPrompts.length;
    this.recallDraft = '';

    const abort = new AbortController();
    this.activeAbort = abort;

    this.setState((s) => ({
      view: 'chat',
      chatInput: '',
      chatBusy: true,
      chatNotice: 'Connecting to Ghost…',
      widget: null,
      widgetInput: '',
      chatHistory: [...s.chatHistory, {kind: 'user' as const, text: message}].slice(-160)
    }));

    const origin = this.sidecarOrigin();
    try {
      const dbgRes = await fetch(`${origin}/api/ghost/debug`, {signal: abort.signal});
      if (!dbgRes.ok) throw new Error(`Hyperia returned HTTP ${dbgRes.status}.`);
      const dbg = await dbgRes.json();
      const provider = String(dbg?.provider || '').trim();
      const model = String(dbg?.model || '').trim();
      if (!provider || provider === 'none' || !model) {
        throw new Error('Configure a Hyperia provider and model first (press C for Configure).');
      }
      if (!this.unmounted) {
        this.setState({ghostProvider: provider, ghostModel: model, hyperiaConfigured: true});
      }
      if (dbg?.state === 'running') {
        throw new Error('Shared Ghost is already working in another pane. Try again in a moment.');
      }

      if (!this.unmounted) this.setState({chatNotice: 'Esc stop'});
      const res = await fetch(`${origin}/api/ghost/chat`, {
        method: 'POST',
        headers: {'Content-Type': 'application/json'},
        body: JSON.stringify({message}),
        signal: abort.signal
      });
      if (!res.ok) throw new Error(`Ghost returned HTTP ${res.status}.`);
      if (!res.body) throw new Error('Expected a Ghost event stream.');

      const reader = res.body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      let gotAnyReply = false;

      let streaming = true;
      while (streaming) {
        const {done, value} = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, {stream: true});
        let match: RegExpExecArray | null;
        while ((match = /\r?\n\r?\n/.exec(buffer)) !== null) {
          const block = buffer.slice(0, match.index);
          buffer = buffer.slice(match.index + match[0].length);
          const dataLines = block
            .split(/\r?\n/)
            .filter((line) => line.startsWith('data:'))
            .map((line) => line.slice(5).trimStart())
            .join('\n');
          if (!dataLines) continue;
          let ev: any;
          try {
            ev = JSON.parse(dataLines);
          } catch {
            continue;
          }
          if (this.unmounted || abort.signal.aborted) {
            streaming = false;
            break;
          }
          switch (ev.type) {
            case 'text_delta':
              gotAnyReply = true;
              this.appendAssistantDelta(String(ev.text || ''));
              break;
            case 'tool_start':
              gotAnyReply = true;
              this.appendMessage({kind: 'tool', text: String(ev.name || 'tool')});
              break;
            case 'show_widget': {
              gotAnyReply = true;
              const data = ev.input || {};
              const kind =
                ev.kind === 'picker' || ev.kind === 'button' || ev.kind === 'input' ? ev.kind : 'unsupported';
              this.setState({
                widget: {
                  id: String(ev.id || data.id || ''),
                  kind,
                  prompt: data.prompt,
                  label: data.label,
                  hint: data.hint,
                  inputKind: data.kind,
                  options: Array.isArray(data.options) ? data.options : undefined
                },
                widgetInput: '',
                chatNotice: 'Respond to widget or press Esc to dismiss'
              });
              break;
            }
            case 'retrying':
              this.appendMessage({kind: 'info', text: 'Provider retrying…'});
              break;
            case 'watercooler':
              this.appendMessage({kind: 'info', text: 'Ghost paused.'});
              break;
            case 'error':
              throw new Error(String(ev.message || 'Ghost reported an error. Check your provider in /agent/config.'));
            case 'done':
              streaming = false;
              break;
          }
        }
      }
      if (!gotAnyReply && !abort.signal.aborted) {
        this.appendMessage({kind: 'error', text: 'No response from Ghost.'});
      }
    } catch (err: any) {
      if (!abort.signal.aborted && !this.unmounted) {
        this.appendMessage({
          kind: 'error',
          text: err?.message || 'Hyperia sidecar unavailable or stream interrupted.'
        });
      }
    } finally {
      if (this.activeAbort === abort) this.activeAbort = null;
      if (!this.unmounted) {
        this.setState({chatBusy: false, widget: null, chatNotice: undefined});
        requestAnimationFrame(() => this.chatInputRef.current?.focus());
      }
    }
  };

  private stopGhost = async () => {
    const abort = this.activeAbort;
    if (abort) {
      abort.abort();
      this.activeAbort = null;
    }
    try {
      await fetch(`${this.sidecarOrigin()}/api/ghost/stop`, {
        method: 'POST',
        headers: {'Content-Type': 'application/json'},
        body: '{}'
      });
      if (!this.unmounted) {
        this.appendMessage({kind: 'info', text: 'Stop requested. A running tool may still finish.'});
      }
    } catch {
      if (!this.unmounted) {
        this.appendMessage({kind: 'info', text: 'Stopped.'});
      }
    } finally {
      if (!this.unmounted) {
        this.setState({chatBusy: false, widget: null, chatNotice: undefined});
      }
    }
  };

  private submitWidgetResponse = async (dismissed: boolean, explicitValue?: string) => {
    const {widget, widgetInput} = this.state;
    if (!widget || widget.sending) return;
    this.setState({widget: {...widget, sending: true}});
    const payload = dismissed
      ? {id: widget.id, dismissed: true}
      : {id: widget.id, value: explicitValue !== undefined ? explicitValue : widgetInput};
    try {
      const r = await fetch(`${this.sidecarOrigin()}/api/ghost/ui-response`, {
        method: 'POST',
        headers: {'Content-Type': 'application/json'},
        body: JSON.stringify(payload)
      });
      const j = await r.json().catch(() => ({}));
      if (!r.ok || !j?.ok) throw new Error('Widget reply rejected');
      if (!this.unmounted) {
        this.setState({widget: null, widgetInput: '', chatNotice: 'Esc stop'});
      }
    } catch {
      if (!this.unmounted) {
        this.setState({widget: {...widget, sending: false}, chatNotice: 'Widget reply failed'});
      }
    }
  };

  // --- Install view (100% preserved) ---

  private renderInstallView() {
    const {profiles, pickerZoom} = this.props;
    const profileList: any[] = profiles || [];
    const installedNames = new Set(profileList.map((p: any) => String(p.name).toLowerCase()));

    return (
      <div className="term_pickerContainer hy-picker-root hy-picker-root--scroll" style={{zoom: pickerZoom}}>
        <div className="hy-picker-stack hy-picker-stack--tight">
          <div className="hy-picker-row">
            <span onClick={() => this.returnToPicker()} className="hy-picker-back">
              <i className="ti ti-arrow-left hy-picker-backIcon" aria-hidden="true" />
              Back
            </span>
            <div className="hy-picker-installTitle">Install an Agent</div>
            <span className="hy-picker-spacer" />
          </div>

          {INSTALL_CATALOG.map((entry) => {
            const {icon, style} = agentIconClass(entry.name);
            const installed = installedNames.has(entry.name.toLowerCase());
            const command = isWindows ? entry.win : entry.unix;
            const referenceOnly = !command && !!entry.unix;
            const shown = command || entry.unix;
            const copied = this.state.copiedInstall === shown;
            return (
              <div key={entry.name} className="hy-picker-row hy-picker-row--stack hy-picker-row--entry">
                <div className="hy-picker-line">
                  <i className={`${icon} hy-picker-agentIcon`} style={style} aria-hidden="true" />
                  <span className="hy-picker-entryName">{entry.name}</span>
                  {installed && <span className="hy-picker-ok">✓ installed</span>}
                  <span className="hy-picker-grow" />
                  {entry.configure && (
                    <span
                      onClick={() => this.openAgentConfig()}
                      title="Configure the Hyperia agent"
                      className="hy-picker-badge hy-picker-info"
                    >
                      Configure
                    </span>
                  )}
                  {(command || referenceOnly) && (
                    <span
                      onClick={() => shown && this.copyInstall(shown)}
                      title="Copy command"
                      className="hy-picker-badge"
                    >
                      {copied ? 'copied ✓' : 'copy'}
                    </span>
                  )}
                  {command && (
                    <span
                      onClick={() => this.openInstallShell(command)}
                      title="Open a shell with this command typed — press Enter yourself"
                      className="hy-picker-badge hy-picker-info"
                    >
                      open in shell
                    </span>
                  )}
                </div>
                {shown && <div className="hy-picker-cmd">{shown}</div>}
                {entry.note && <div className="hy-picker-note">{entry.note}</div>}
              </div>
            );
          })}
        </div>
      </div>
    );
  }

  private buildShellItems(): ComboItem[] {
    const shellProfiles = pickerShellProfiles(this.props.profiles || []);
    return shellProfiles.map((p: any) => {
      const displayName = capitalize(p.name);
      return {
        key: p.name,
        label: displayName,
        iconClass: shellIconClass(p.name),
        onSelect: () => this.launchShell(p.name),
        onEdit: p.kind ? () => this.props.onEditProfile('shell', p) : undefined
      };
    });
  }

  private resolveDefaultShell(shellItems: ComboItem[]): ComboItem | undefined {
    const name = resolvePickerShell(
      shellItems.map((i) => i.key),
      this.state.lastUsedShell,
      this.props.defaultProfile
    );
    return shellItems.find((i) => i.key === name);
  }

  private buildSessionItems(): ComboItem[] {
    return (this.state.savedWorkspaces || []).map((ws) => {
      const total = ws.panes + ws.webPanes;
      return {
        key: ws.name,
        label: ws.name + (total ? `  ·  ${total} ${total === 1 ? 'pane' : 'panes'}` : ''),
        iconClass: 'ti ti-bookmark',
        iconStyle: {color: 'var(--info-text)'},
        onSelect: () => this.restoreSession(ws.name),
        onDelete: () => this.deleteSession(ws.name)
      };
    });
  }

  private resolveDefaultSession(sessionItems: ComboItem[]): ComboItem | undefined {
    return (
      (this.state.lastUsedSession && sessionItems.find((i) => i.key === this.state.lastUsedSession)) || sessionItems[0]
    );
  }

  private buildAgentItems(): ComboItem[] {
    const profileList: any[] = this.props.profiles || [];
    const agentItems: ComboItem[] = [];
    for (const p of profileList) {
      const n = p.name.toLowerCase();
      if (!AGENT_NAMES.has(n)) continue;
      const {icon, style} = agentIconClass(p.name);
      agentItems.push({
        key: p.name,
        label: p.name,
        iconClass: icon,
        iconStyle: style,
        onSelect: () => this.launchAgent(p.name)
      });
    }
    if (this.state.hyperiaConfigured) {
      agentItems.push({
        key: 'Hyperia',
        label: 'Hyperia',
        iconClass: 'ti ti-ghost',
        iconStyle: {color: 'var(--info-text)'},
        onSelect: () => this.launchHyperiaGhost(),
        onConfigure: () => this.openAgentConfig()
      });
    }
    const agentRank = (label: string): number => {
      const n = label.toLowerCase();
      if (n === 'hyperia') return 0;
      if (n === 'nemesis8') return 1;
      if (n === 'nemesis8 danger') return 2;
      return 3;
    };
    agentItems.sort((a, b) => agentRank(a.label) - agentRank(b.label));
    for (const p of profileList.filter(
      (agentProfile: any) => agentProfile.kind === 'agent' && profileFitsPlatform(agentProfile)
    )) {
      agentItems.push({
        key: p.name,
        label: p.name,
        iconClass: 'ti ti-robot',
        onSelect: () => this.launchAgent(p.name),
        onEdit: () => this.props.onEditProfile('agent', p)
      });
    }
    return agentItems;
  }

  private renderGhostWidget() {
    const {widget, widgetInput} = this.state;
    if (!widget) return null;
    return (
      <div className="hy-tui-widget">
        {widget.prompt && <div className="hy-tui-widgetPrompt">{widget.prompt}</div>}
        {widget.kind === 'picker' && widget.options && (
          <div className="hy-tui-widgetOpts">
            {widget.options.map((opt, idx) => (
              <button
                key={`${opt.value}-${idx}`}
                type="button"
                disabled={widget.sending}
                className="hy-tui-widgetBtn"
                onClick={() => void this.submitWidgetResponse(false, opt.value)}
              >
                {opt.label || opt.value}
              </button>
            ))}
            <button
              type="button"
              disabled={widget.sending}
              className="hy-tui-widgetBtn hy-tui-widgetBtn--ghost"
              onClick={() => void this.submitWidgetResponse(true)}
            >
              Dismiss
            </button>
          </div>
        )}
        {widget.kind === 'button' && (
          <div className="hy-tui-widgetOpts">
            <button
              type="button"
              disabled={widget.sending}
              className="hy-tui-widgetBtn"
              onClick={() => void this.submitWidgetResponse(false, 'clicked')}
            >
              {widget.label || 'Confirm'}
            </button>
            <button
              type="button"
              disabled={widget.sending}
              className="hy-tui-widgetBtn hy-tui-widgetBtn--ghost"
              onClick={() => void this.submitWidgetResponse(true)}
            >
              Dismiss
            </button>
          </div>
        )}
        {widget.kind === 'input' && (
          <div className="hy-tui-widgetOpts">
            <input
              type={widget.inputKind === 'password' ? 'password' : 'text'}
              value={widgetInput}
              autoFocus
              className="hy-picker-input"
              style={{
                border: '0.5px solid var(--border-neutral)',
                borderRadius: 4,
                padding: '4px 8px',
                height: 26,
                minWidth: 180
              }}
              onChange={(e) => this.setState({widgetInput: e.target.value})}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  void this.submitWidgetResponse(false);
                } else if (e.key === 'Escape') {
                  e.preventDefault();
                  void this.submitWidgetResponse(true);
                }
              }}
            />
            <button
              type="button"
              disabled={widget.sending}
              className="hy-tui-widgetBtn"
              onClick={() => void this.submitWidgetResponse(false)}
            >
              Send
            </button>
            <button
              type="button"
              disabled={widget.sending}
              className="hy-tui-widgetBtn hy-tui-widgetBtn--ghost"
              onClick={() => void this.submitWidgetResponse(true)}
            >
              Dismiss
            </button>
          </div>
        )}
        {widget.kind === 'unsupported' && (
          <div className="hy-tui-widgetOpts">
            <button
              type="button"
              disabled={widget.sending}
              className="hy-tui-widgetBtn hy-tui-widgetBtn--ghost"
              onClick={() => void this.submitWidgetResponse(true)}
            >
              Dismiss
            </button>
          </div>
        )}
      </div>
    );
  }

  render() {
    const {urlInput, urlError, pickerZoom, isGlimmerActive} = this.props;
    const {
      view,
      motion,
      chatInput,
      chatHistory,
      chatBusy,
      chatNotice,
      widget,
      spinnerTick,
      ghostProvider,
      ghostModel,
      checkingUpdate,
      updateSummary,
      updateAvailable
    } = this.state;

    if (view === 'install') {
      return this.renderInstallView();
    }

    const shellItems = this.buildShellItems();
    const defaultShellItem = this.resolveDefaultShell(shellItems);
    const shellDefaultText = defaultShellItem ? defaultShellItem.label : '';

    const agentItems = this.buildAgentItems();
    const rememberedAgentItem = this.state.lastUsedAgent && agentItems.find((i) => i.key === this.state.lastUsedAgent);
    const defaultAgentItem = rememberedAgentItem || agentItems[0];
    const agentDefaultText = defaultAgentItem ? defaultAgentItem.label : '';

    const sessionItems = this.buildSessionItems();
    const defaultSessionItem = this.resolveDefaultSession(sessionItems);
    const sessionDefaultText = defaultSessionItem ? defaultSessionItem.key : '';

    const isChat = view === 'chat';
    const working = chatBusy && !widget;
    const provLabel = formatProvider(ghostProvider);
    const modelBadge =
      provLabel && ghostModel
        ? `${provLabel} / ${ghostModel}`
        : ghostModel
          ? ghostModel
          : 'Unconfigured · click to set';
    const updateCmd = this.updateCommand();
    const updateCopied = this.state.copiedInstall === updateCmd;

    return (
      <div
        ref={this.rootRef}
        tabIndex={-1}
        className="term_pickerContainer hy-picker-root"
        style={{zoom: pickerZoom}}
        onMouseDown={(e) => {
          this.props.onActivate?.();
          const t = e.target as HTMLElement | null;
          const typing = !!t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable);
          if (!e.defaultPrevented && !typing && !isChat) {
            this.rootRef.current?.focus({preventScroll: true});
          }
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
          try {
            rpc.emit('open context menu', '');
          } catch {
            /* rpc not ready yet */
          }
        }}
      >
        {/* ZONE 1: Picker controls (main mode) OR collapsed Esc header (chat mode) */}
        {isChat ? (
          <div className="hy-tui-chatBar">
            <button type="button" className="hy-tui-backBtn" onClick={this.returnToPicker}>
              ‹ Esc Picker
            </button>
            <span>Hyperia / Ghost</span>
          </div>
        ) : (
          <div className="hy-picker-stack">
            <div className="hy-picker-row">
              <div className="hy-picker-label" title="Press W — open the Hyperia guide">
                <span>New Webpane</span>
              </div>
              <div className="hy-picker-boxCol">
                <UrlPicker
                  value={urlInput || ''}
                  onChange={(v) => this.props.onUrlChange(v)}
                  onNavigate={(url) => this.props.onSubmitUrl(url)}
                />
                {urlError && <div className="hy-picker-urlError">{urlError}</div>}
              </div>
            </div>

            <InlineCombobox
              label="New Shell"
              leadingIcon="ti ti-terminal-2"
              items={shellItems}
              defaultText={shellDefaultText}
              placeholder="Type to filter shells…"
              addLabel="add a shell"
              createLabel="create new shell"
              onAdd={() => this.props.onOpenCustomModal('shell')}
              isGlimmerActive={isGlimmerActive}
              keyHint="S"
              keyHintTitle={`Press S — launch ${shellDefaultText || 'the default shell'}`}
            />

            <InlineCombobox
              label="New Agent"
              leadingIcon="ti ti-robot"
              items={agentItems}
              defaultText={agentDefaultText}
              placeholder="Type to filter agents…"
              addLabel="install an agent"
              createLabel="install an agent:"
              onAdd={() => this.setState({view: 'install'})}
              isGlimmerActive={isGlimmerActive}
              keyHint="A"
              keyHintTitle={`Press A — launch ${rememberedAgentItem ? rememberedAgentItem.label : 'Hyperia Ghost'}`}
            />

            {sessionItems.length > 0 && (
              <InlineCombobox
                label="Saved Tabs"
                leadingIcon="ti ti-bookmark"
                items={sessionItems}
                defaultText={sessionDefaultText}
                placeholder="Type to filter sessions…"
                isGlimmerActive={isGlimmerActive}
                keyHint="R"
                keyHintTitle={`Press R — restore ${sessionDefaultText || 'the last session'}`}
              />
            )}

            <div className="hy-picker-row hy-picker-row--links">
              <button
                type="button"
                className="hy-tui-action"
                onClick={this.openDashboardPane}
                title="Open the Hyperia dashboard in this pane"
              >
                <span className="hy-tui-key">[D]</span>
                <span>Dashboard</span>
              </button>
              <button
                type="button"
                className="hy-tui-action"
                onClick={this.openAgentConfig}
                title="Open Hyperia provider, services & Hertz Pi configuration"
              >
                <span className="hy-tui-key">[C]</span>
                <span>Configure</span>
              </button>
              <button
                type="button"
                className="hy-tui-action"
                onClick={() => void this.checkForUpdates()}
                disabled={checkingUpdate}
                title="Check installed vs published version on deepbluedynamics.com (read-only)"
              >
                <span className="hy-tui-key">[U]</span>
                <span>{checkingUpdate ? 'Checking…' : 'Check for updates'}</span>
              </button>
            </div>

            {updateSummary && (
              <div className="hy-tui-updateBar" role="status">
                <span>{updateSummary}</span>
                {updateAvailable && (
                  <>
                    <span
                      className="hy-picker-badge"
                      onClick={() => this.copyInstall(updateCmd)}
                      title="Copy the update command"
                    >
                      {updateCopied ? 'copied ✓' : 'copy'}
                    </span>
                    <span
                      className="hy-picker-badge hy-picker-badge--mint"
                      onClick={() => this.openInstallShell(updateCmd)}
                      title="Open a shell with the update command typed — press Enter yourself"
                    >
                      run
                    </span>
                  </>
                )}
              </div>
            )}
          </div>
        )}

        {/* ZONE 2: Ambient Braille Water + Pixel Ghost canvas, plus chat transcript when in chat mode */}
        <div className="hy-tui-stage">
          <GhostCanvas motion={motion} working={working} compact={isChat && chatHistory.length > 0} />

          {isChat && (
            <div ref={this.transcriptRef} className="hy-tui-transcript">
              {chatHistory.map((m, idx) => {
                const tag =
                  m.kind === 'user'
                    ? '❯'
                    : m.kind === 'tool'
                      ? '↳'
                      : m.kind === 'assistant'
                        ? '◆'
                        : m.kind === 'error'
                          ? '!'
                          : '·';
                return (
                  <div key={idx} className={`hy-tui-msg${m.kind === 'tool' ? ' hy-tui-msg--tool' : ''}`}>
                    <span className={`hy-tui-tag hy-tui-tag--${m.kind}`}>{tag}</span>
                    <span className={`hy-tui-body--${m.kind}`}>{m.text}</span>
                  </div>
                );
              })}
              {working && (
                <div className="hy-tui-msg">
                  <span className="hy-tui-tag hy-tui-tag--assistant">
                    {motion ? SPINNER_FRAMES[spinnerTick] : SPINNER_FRAMES[0]}
                  </span>
                  <span className="hy-tui-body--assistant" style={{color: '#6cf8d4'}}>
                    Working…
                  </span>
                </div>
              )}
              {this.renderGhostWidget()}
            </div>
          )}
        </div>

        {/* ZONE 3: Pinned bottom ◆ Hyperia Prompt Shelf */}
        <div className="hy-tui-shelf">
          {chatNotice && <div className="hy-tui-notice">{chatNotice}</div>}
          <div className="hy-tui-shelfHeader">
            <span className="hy-tui-brand">{working ? '◆ Hyperia · working' : '◆ Hyperia'}</span>
            <span
              className={`hy-tui-model${!ghostModel ? ' hy-tui-model--dim' : ''}`}
              onClick={this.openAgentConfig}
              title="Click to configure Hyperia provider, model, and Hertz Pi pairing"
            >
              {modelBadge}
            </span>
          </div>
          <div className={`hy-tui-rule${isChat ? ' hy-tui-rule--active' : ''}`} />
          <div className="hy-tui-promptRow">
            <span className="hy-tui-caret">❯</span>
            <input
              ref={this.chatInputRef}
              type="text"
              value={chatInput}
              disabled={working}
              placeholder={isChat ? 'Ask Hyperia…' : 'Ask Hyperia about this tab…'}
              className="hy-tui-promptInput"
              onFocus={() => {
                if (!isChat) this.setState({view: 'chat'});
              }}
              onChange={(e) => this.setState({chatInput: e.target.value})}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault();
                  e.stopPropagation();
                  void this.sendChatMessage();
                } else if (e.key === 'Escape') {
                  e.preventDefault();
                  e.stopPropagation();
                  if (widget) void this.submitWidgetResponse(true);
                  else if (chatBusy) void this.stopGhost();
                  else this.returnToPicker();
                } else if (e.key === 'ArrowUp' && this.pastPrompts.length > 0) {
                  e.preventDefault();
                  if (this.recallIndex === this.pastPrompts.length) this.recallDraft = this.state.chatInput;
                  this.recallIndex = Math.max(0, this.recallIndex - 1);
                  this.setState({chatInput: this.pastPrompts[this.recallIndex] || ''});
                } else if (e.key === 'ArrowDown' && this.pastPrompts.length > 0) {
                  e.preventDefault();
                  this.recallIndex = Math.min(this.pastPrompts.length, this.recallIndex + 1);
                  this.setState({
                    chatInput:
                      this.recallIndex === this.pastPrompts.length
                        ? this.recallDraft
                        : this.pastPrompts[this.recallIndex] || ''
                  });
                }
              }}
            />
            {working ? (
              <span
                className="hy-picker-badge hy-picker-badge--mint"
                onClick={() => void this.stopGhost()}
                title="Stop current turn (Esc)"
              >
                [Esc] stop
              </span>
            ) : isChat ? (
              <span
                className="hy-picker-badge hy-picker-badge--mint"
                onClick={() => void this.sendChatMessage()}
                title="Send message (Enter)"
              >
                [Enter]
              </span>
            ) : (
              <span
                className="hy-picker-badge hy-picker-badge--mint"
                onClick={() => this.enterChat(true)}
                title="Focus Hyperia Ghost chat (Tab)"
              >
                [Tab]
              </span>
            )}
          </div>
          <div className="hy-tui-rule" />
          <div className="hy-tui-foot">
            <span>
              {working
                ? 'Esc interrupt'
                : isChat
                  ? 'Enter send   ↑↓ recall   Esc picker'
                  : 'W/S/A/R pick   D/C/U actions   Tab ask'}
            </span>
            <button type="button" className="hy-tui-motionToggle" onClick={this.toggleMotion}>
              {motion ? 'F2 effects on' : 'F2 effects off'}
            </button>
          </div>
        </div>
      </div>
    );
  }
}

export default NewPanePicker;
