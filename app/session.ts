import {randomBytes} from 'crypto';
import {EventEmitter} from 'events';
import {copyFileSync, existsSync, mkdirSync, writeFileSync} from 'fs';
import {join, resolve} from 'path';
import {StringDecoder} from 'string_decoder';

import {app} from 'electron';

import defaultShell from 'default-shell';
import type {IPty, IWindowsPtyForkOptions, spawn as npSpawn} from 'node-pty';
import osLocale from 'os-locale';
import shellEnv from 'shell-env';

import * as config from './config';
import {productName, version} from './package.json';
import {getDecoratedEnv} from './plugins';
import {agentProxyEnv, agentTelemetryEnv} from './utils/agent-telemetry-env';
import {getFallBackShellConfig} from './utils/shell-fallback';

const createNodePtyError = () =>
  new Error(
    '`node-pty` failed to load. Typically this means that it was built incorrectly. Please check the `readme.md` to more info.'
  );

let spawn: typeof npSpawn;
try {
  // eslint-disable-next-line @typescript-eslint/no-var-requires
  spawn = require('node-pty').spawn;
} catch (err) {
  throw createNodePtyError();
}

const useConpty = config.getConfig().useConpty;

// Max duration to batch session data before sending it to the renderer process.
const BATCH_DURATION_MS = 16;

// Max size of a session data batch. Note that this value can be exceeded by ~4k
// (chunk sizes seem to be 4k at the most)
const BATCH_MAX_SIZE = 200 * 1024;

// Data coming from the pty is sent to the renderer process for further
// vt parsing and rendering. This class batches data to minimize the number of
// IPC calls. It also reduces GC pressure and CPU cost: each chunk is prefixed
// with the window ID which is then stripped on the renderer process and this
// overhead is reduced with batching.
class DataBatcher extends EventEmitter {
  uid: string;
  decoder: StringDecoder;
  data!: string;
  timeout!: NodeJS.Timeout | null;
  constructor(uid: string) {
    super();
    this.uid = uid;
    this.decoder = new StringDecoder('utf8');

    this.reset();
  }

  reset() {
    this.data = this.uid;
    this.timeout = null;
  }

  write(chunk: Buffer | string) {
    if (this.data.length + chunk.length >= BATCH_MAX_SIZE) {
      // We've reached the max batch size. Flush it and start another one
      if (this.timeout) {
        clearTimeout(this.timeout);
        this.timeout = null;
      }
      this.flush();
    }

    this.data += typeof chunk === 'string' ? chunk : this.decoder.write(chunk);

    if (!this.timeout) {
      this.timeout = setTimeout(() => this.flush(), BATCH_DURATION_MS);
    }
  }

  flush() {
    // Reset before emitting to allow for potential reentrancy
    const data = this.data;
    this.reset();

    this.emit('flush', data);
  }
}

interface SessionOptions {
  uid: string;
  rows?: number;
  cols?: number;
  cwd?: string;
  shell?: string;
  shellArgs?: string[];
  profile: string;
}
export default class Session extends EventEmitter {
  pty: IPty | null;
  // Last size we resized the pty to, so a two-axis resize can be detected and
  // split into single-axis steps (see resize() — the 2x2 quick-layout scrollback fix).
  lastResize?: {cols: number; rows: number};
  private resizeTimer?: NodeJS.Timeout;
  private resizePty?: IPty;
  batcher: DataBatcher | null;
  shell: string | null;
  ended: boolean;
  initTimestamp: number;
  profile!: string;
  cwd!: string;
  /** True once the shell sent an integration mark; gates the reconnect replay. */
  integrationSeen = false;
  shellState?: {
    state: 'idle' | 'running';
    lastExit?: number;
    /** Shell-integration-reported command line of the running command (OSC 697). */
    command?: string;
    app?: {
      name: string;
      path: string;
      cmdline: string;
      pid: number;
    };
  };
  // nemesis8 durable-session binding, captured from OSC 777 (nemesis8#106 R1).
  // Present only once an n8 agent in this pane announces itself; consumed by
  // workspace capture to record a resumable session id. Undefined = no binding.
  n8Binding?: {kind: string; sessionId: string; workspace: string; resume: string};
  // Per-pane identity token injected into the PTY env as HYPERIA_AGENT_TOKEN.
  // An agent running in this pane forwards it to the sidecar (MCP Authorization
  // header) so it's identified as THIS pane — gets consent prompts instead of
  // being anonymous. Registered with the sidecar in SessionRegister. This is a
  // low-privilege pane token (NOT the system bypass token).
  agentToken = '';
  constructor(options: SessionOptions) {
    super();
    this.pty = null;
    this.batcher = null;
    this.shell = null;
    this.ended = false;
    this.initTimestamp = new Date().getTime();
    this.init(options);
  }

  init({uid, rows, cols, cwd, shell: _shell, shellArgs: _shellArgs, profile}: SessionOptions) {
    this.profile = profile;
    this.cwd = cwd || '';
    if (profile === 'picker') {
      this.pty = null;
      this.batcher = new DataBatcher(uid);
      this.batcher.on('flush', (data: string) => {
        this.emit('data', data);
      });
      this.shell = null;
      this.ended = false;
      const pickerCwd = this.cwd;
      if (pickerCwd) {
        setImmediate(() => {
          if (!this.ended && this.cwd === pickerCwd) this.emit('cwd', pickerCwd);
        });
      }
      return;
    }
    this.shellState = {state: 'idle'};

    const profileCfg = config.getProfileConfig(profile);
    const envFromConfig = profileCfg.env || {};
    // Base-shell "run a command" profiles carry a `command` string; we weave it
    // into the correct per-shell startup below so it composes with integration
    // instead of being clobbered by the shellArgs rewrite.
    const startupCmd: string =
      typeof (profileCfg as any).command === 'string' ? (profileCfg as any).command.trim() : '';
    const defaultShellArgs = ['--login'];

    const shell = _shell || defaultShell;
    let shellArgs = _shellArgs ? [..._shellArgs] : defaultShellArgs;

    // Mint this pane's identity token and inject it so an in-pane agent can
    // present it to the sidecar (via its MCP Authorization header).
    this.agentToken = `hyp_pane_${randomBytes(16).toString('hex')}`;
    // Connection contract for tools/orchestrators launched from this pane (e.g.
    // nemesis8 wiring a container agent): the MCP endpoint and this pane's uid.
    const hyperiaPort = process.env.HYPERIA_PORT || '9800';

    const cleanEnv = process.env['APPIMAGE'] && process.env['APPDIR'] ? shellEnv.sync(shell) : process.env;
    const baseEnv: Record<string, string> = {
      ...cleanEnv,
      LANG: `${osLocale.sync().replace(/-/, '_')}.UTF-8`,
      TERM: 'xterm-256color',
      COLORTERM: 'truecolor',
      TERM_PROGRAM: productName,
      TERM_PROGRAM_VERSION: version,
      HYPERIA_AGENT_TOKEN: this.agentToken,
      HYPERIA_PANE_TOKEN: this.agentToken,
      HYPERIA_MCP_URL: `http://localhost:${hyperiaPort}/mcp`,
      HYPERIA_PANE: uid,
      ...envFromConfig
    };

    const userConfig = config.getConfig();
    // Claude Code in this pane reports tokens and file edits to the sidecar
    // (OTLP); a user-set collector or variable is left alone.
    Object.assign(
      baseEnv,
      agentTelemetryEnv(baseEnv, {pane: uid, port: hyperiaPort, enabled: userConfig.agentTelemetry !== false})
    );
    // Host agents' network, exact: HTTPS through the sidecar's counting proxy
    // (sidecar port + 13). Off with agentNetworkProxy: false.
    Object.assign(
      baseEnv,
      agentProxyEnv(baseEnv, {
        pane: uid,
        proxyPort: String(Number(hyperiaPort) + 13),
        enabled: userConfig.agentTelemetry !== false && userConfig.agentNetworkProxy !== false
      })
    );
    const shellIntegrationEnabled = userConfig.shellIntegration !== false;
    const staticIntegrationDir = resolve(__dirname, 'static/shell-integration');
    const integrationDir = join(app.getPath('userData'), 'shell-integration');
    const ctlDir = join(app.getPath('userData'), 'panes', uid);

    mkdirSync(ctlDir, {recursive: true});

    // Flipped true once a base-shell `command` is woven into a shell's startup,
    // so the non-integrated fallback below doesn't also run it.
    let startupInjected = false;

    if (shellIntegrationEnabled) {
      try {
        mkdirSync(integrationDir, {recursive: true});
        const integrationFiles = ['hyperia.bash', 'hyperia.fish', 'hyperia.ps1', 'hyperia.zsh'];
        for (const file of integrationFiles) {
          const srcPath = join(staticIntegrationDir, file);
          const destPath = join(integrationDir, file);
          if (existsSync(srcPath)) {
            copyFileSync(srcPath, destPath);
          }
        }
      } catch (err) {
        console.error('Failed to copy shell integration scripts:', err);
      }

      const shellLower = shell.toLowerCase();
      const isBash = shellLower.endsWith('bash') || shellLower.endsWith('bash.exe');
      const isZsh = shellLower.endsWith('zsh') || shellLower.endsWith('zsh.exe');
      const isFish = shellLower.endsWith('fish') || shellLower.endsWith('fish.exe');
      const isPwsh =
        shellLower.endsWith('pwsh') || shellLower.endsWith('pwsh.exe') || shellLower.endsWith('powershell.exe');
      const isWsl = shellLower.endsWith('wsl') || shellLower.endsWith('wsl.exe');

      let finalIntegrationDir = integrationDir;
      let finalCtlDir = ctlDir;

      if (process.platform === 'win32' && (isBash || isZsh || isFish)) {
        finalIntegrationDir = integrationDir.replace(/\\/g, '/');
        finalCtlDir = ctlDir.replace(/\\/g, '/');
      }

      baseEnv.HYPERIA_SHELL_INTEGRATION = '1';
      baseEnv.HYPERIA_INTEGRATION_DIR = finalIntegrationDir;
      baseEnv.HYPERIA_CTL_DIR = finalCtlDir;

      if (isZsh) {
        const zdotdir = join(ctlDir, 'zdotdir');
        mkdirSync(zdotdir, {recursive: true});
        const oldZdotdir = baseEnv.ZDOTDIR || process.env.HOME || '';
        baseEnv.OLD_ZDOTDIR = process.platform === 'win32' ? oldZdotdir.replace(/\\/g, '/') : oldZdotdir;
        baseEnv.ZDOTDIR = process.platform === 'win32' ? zdotdir.replace(/\\/g, '/') : zdotdir;
        writeFileSync(
          join(zdotdir, '.zshrc'),
          `
if [ -f "$OLD_ZDOTDIR/.zshrc" ]; then
  ZDOTDIR="$OLD_ZDOTDIR"
  source "$OLD_ZDOTDIR/.zshrc"
elif [ -f "$HOME/.zshrc" ]; then
  ZDOTDIR="$HOME"
  source "$HOME/.zshrc"
else
  ZDOTDIR="$HOME"
fi
if [ -f "$HYPERIA_INTEGRATION_DIR/hyperia.zsh" ]; then
  source "$HYPERIA_INTEGRATION_DIR/hyperia.zsh"
fi
${startupCmd ? startupCmd + '\n' : ''}`
        );
        if (startupCmd) startupInjected = true;
      } else if (isBash) {
        const bashrcPath = join(ctlDir, 'bashrc');
        writeFileSync(
          bashrcPath,
          `
if [ -f /etc/bash.bashrc ]; then
  source /etc/bash.bashrc
fi
if [ -f ~/.bashrc ]; then
  source ~/.bashrc
fi
if [ -f "$HYPERIA_INTEGRATION_DIR/hyperia.bash" ]; then
  source "$HYPERIA_INTEGRATION_DIR/hyperia.bash"
fi
${startupCmd ? startupCmd + '\n' : ''}`
        );
        if (startupCmd) startupInjected = true;
        shellArgs = ['--rcfile', process.platform === 'win32' ? bashrcPath.replace(/\\/g, '/') : bashrcPath];
      } else if (isFish) {
        const fishScript = join(integrationDir, 'hyperia.fish');
        shellArgs = [
          '--init-command',
          `source "${process.platform === 'win32' ? fishScript.replace(/\\/g, '/') : fishScript}"${startupCmd ? '; ' + startupCmd : ''}`
        ].concat(_shellArgs || []);
        if (startupCmd) startupInjected = true;
      } else if (isPwsh) {
        const ps1 = join(integrationDir, 'hyperia.ps1');
        if (startupCmd) {
          // Pass integration + the user command as a base64 -EncodedCommand.
          // The payload is inert base64 (no quotes/spaces/backslashes/dashes), so
          // ConPTY command-line quoting can't corrupt it — a plain -Command was
          // mangling the ssh args into garbage (`ssh: unknown option -- -`).
          // -NoExit keeps the pane after the command exits.
          const script = `. "${ps1}"; ${startupCmd}`;
          const encoded = Buffer.from(script, 'utf16le').toString('base64');
          shellArgs = ['-NoExit', '-EncodedCommand', encoded].concat(_shellArgs || []);
          startupInjected = true;
        } else {
          shellArgs = ['-NoExit', '-Command', `. "${ps1}"`].concat(_shellArgs || []);
        }
      } else if (isWsl) {
        // Write the bashrc file on the Windows side
        const bashrcPath = join(ctlDir, 'bashrc');
        writeFileSync(
          bashrcPath,
          `
if [ -f /etc/bash.bashrc ]; then
  source /etc/bash.bashrc
fi
if [ -f ~/.bashrc ]; then
  source ~/.bashrc
fi
if [ -f "$HYPERIA_INTEGRATION_DIR/hyperia.bash" ]; then
  source "$HYPERIA_INTEGRATION_DIR/hyperia.bash"
fi
`
        );
        // Share variables and translate paths from Windows to WSL via WSLENV /p flag
        const wslenv = process.env.WSLENV || '';
        const vars = [
          'HYPERIA_SHELL_INTEGRATION',
          'HYPERIA_INTEGRATION_DIR/p',
          'HYPERIA_CTL_DIR/p',
          'HYPERIA_AGENT_TOKEN',
          'HYPERIA_PANE_TOKEN',
          'HYPERIA_MCP_URL',
          'HYPERIA_PANE'
        ];
        baseEnv.WSLENV = Array.from(new Set(wslenv.split(':').concat(vars)))
          .filter(Boolean)
          .join(':');

        const distroArgs = _shellArgs ? [..._shellArgs] : [];
        shellArgs = distroArgs.concat(['--', 'bash', '-c', 'exec bash --rcfile "$HYPERIA_CTL_DIR/bashrc" -i']);
      }
    }

    // Base-shell command that integration didn't wrap (cmd.exe, or integration
    // disabled): run it directly and keep the pane interactive afterward.
    if (startupCmd && !startupInjected) {
      const sl = shell.toLowerCase();
      if (sl.endsWith('cmd.exe') || sl.endsWith('cmd')) {
        shellArgs = ['/k', startupCmd];
      } else if (sl.endsWith('pwsh.exe') || sl.endsWith('pwsh') || sl.endsWith('powershell.exe')) {
        shellArgs = ['-NoExit', '-Command', startupCmd];
      } else {
        shellArgs = ['-i', '-c', `${startupCmd}; exec "${shell}" -i`];
      }
    }

    const options: IWindowsPtyForkOptions = {
      cols,
      rows,
      cwd,
      env: getDecoratedEnv(baseEnv)
    };

    // if config do not set the useConpty, it will be judged by the node-pty
    if (typeof useConpty === 'boolean') {
      options.useConpty = useConpty;
    }

    try {
      this.pty = spawn(shell, shellArgs, options);
    } catch (_err) {
      const err = _err as {message: string};
      if (/is not a function/.test(err.message)) {
        throw createNodePtyError();
      }
      // node-pty's WindowsPtyAgent throws "File not found" when the cwd can't be
      // resolved on this host (e.g. an agent in a container passed /workspace/...).
      // Retry once without the cwd so the pane still opens instead of crashing
      // the main process with an uncaught exception.
      if (options.cwd) {
        try {
          delete (options as {cwd?: string}).cwd;
          this.cwd = '';
          this.pty = spawn(shell, shellArgs, options);
        } catch {
          throw err;
        }
      } else {
        throw err;
      }
    }

    // Emit the spawn cwd immediately so the renderer's path bar / directory
    // picker and sessionCwd prop are correct from the very first render — before
    // any shell-integration OSC 7 cwd report arrives (which only fires at a
    // prompt). Without this, a pane spawned with a startup command that takes
    // over the PTY (e.g. n8/docker) never reports its cwd via OSC 7, so the
    // path bar stays on home / terminal_status reports empty. The OSC 7 handler
    // below still updates cwd on every real prompt change.
    // Defer initial cwd emit until window.ts attaches session listeners.
    const initialCwd = this.cwd;
    if (initialCwd) {
      setImmediate(() => {
        if (!this.ended && this.cwd === initialCwd) this.emit('cwd', initialCwd);
      });
    }

    this.batcher = new DataBatcher(uid);
    let oscBuffer = '';
    this.pty.onData((chunk) => {
      if (this.ended) {
        return;
      }

      // Parse OSC 7, 133, and 697 sequences. The control
      // characters (ESC \x1b, BEL \x07) are an intrinsic part of the OSC
      // wire format, so no-control-regex is intentionally disabled here.
      oscBuffer += chunk;
      let match;
      // RegExp to match OSC sequences: \x1b] (code) ; (content) BEL or ST.
      // 777 = the nemesis8 session-binding announcement (DeepBlueDynamics/
      // nemesis8#106 R1): ESC ] 777 ; n8 ; session=<uuid> ; workspace=<path> ;
      // event=<start|resume|attach> BEL. Captured passively so a workspace
      // snapshot can record which n8 session a pane hosts (hyperia#172); no
      // OSC → no binding → unchanged behaviour.
      // eslint-disable-next-line no-control-regex
      const oscRegex = /\x1b\](7|133|697|777);(.*?)(?:\x07|\x1b\\)/g;

      let lastIndex = 0;
      while ((match = oscRegex.exec(oscBuffer)) !== null) {
        const code = match[1];
        const content = match[2];
        lastIndex = oscRegex.lastIndex;

        if (code === '7') {
          // eslint-disable-next-line no-control-regex
          const fileMatch = /^file:\/\/[^/\x07\x1b]*(.*)/.exec(content);
          if (fileMatch) {
            const uriPath = fileMatch[1];
            try {
              let rawPath = decodeURIComponent(uriPath);
              if (process.platform === 'win32') {
                if (/^\/[a-zA-Z]:/.test(rawPath)) {
                  rawPath = rawPath.slice(1);
                }
                rawPath = rawPath.replace(/\//g, '\\');
              }
              if (rawPath && rawPath !== this.cwd) {
                this.cwd = rawPath;
                this.emit('cwd', rawPath);
              }
            } catch (e) {
              console.error('Failed to decode OSC 7 URI:', uriPath, e);
            }
          }
        } else if (code === '133') {
          this.integrationSeen = true;
          const parts = content.split(';');
          const action = parts[0].trim();
          if (action === 'A' || action === 'B' || action === 'C' || action === 'D') {
            // Prompt redraws emit 133 D then A then B (hyperia.ps1 prompt).
            // Those marks update idle/running and lastExit only. 697 is what
            // replaces the app record; dropping it here made a live n8 look
            // like a busy shell after the first redraw.
            const exitCodeStr = action === 'D' ? parts[1]?.trim() : undefined;
            const parsedExit = exitCodeStr ? parseInt(exitCodeStr, 10) : undefined;
            const previous = this.shellState;
            this.shellState = {
              state: action === 'C' ? 'running' : 'idle',
              lastExit: action === 'D' && !isNaN(parsedExit as any) ? parsedExit : previous?.lastExit,
              command: previous?.command,
              app: previous?.app
            };
            this.emit('shellstate', this.shellState);
          }
        } else if (code === '697') {
          this.integrationSeen = true;
          const pairs = content.split(';');
          const data: Record<string, string> = {};
          for (const pair of pairs) {
            const idx = pair.indexOf('=');
            if (idx !== -1) {
              const k = pair.substring(0, idx).trim();
              const v = pair.substring(idx + 1).trim();
              data[k] = v;
            }
          }

          const decodeBase64 = (s: string | undefined): string => {
            if (!s) return '';
            try {
              return Buffer.from(s, 'base64').toString('utf8');
            } catch {
              return '';
            }
          };

          const cmd = decodeBase64(data['cmd']);
          const appPath = decodeBase64(data['app']);
          const argv0 = decodeBase64(data['argv0']);
          const pid = data['pid'] ? parseInt(data['pid'], 10) : undefined;

          let name = argv0 || '';
          if (!name && appPath) {
            name = appPath.split(/[/\\]/).pop() || '';
          }

          this.shellState = {
            state: this.shellState?.state || 'idle',
            lastExit: this.shellState?.lastExit,
            // The shell-integration-REPORTED command line (preexec), the only
            // trustworthy "what is this pane running" — workspace save offers
            // it as a resume-once candidate. Cleared with the rest of the state
            // at the next prompt (133;A/B) or command end (133;D).
            command: cmd || undefined,
            app:
              appPath || cmd || name
                ? {
                    name,
                    path: appPath,
                    cmdline: cmd,
                    pid: pid || 0
                  }
                : undefined
          };
          this.emit('shellstate', this.shellState);
        } else if (code === '777') {
          // nemesis8 session binding (nemesis8#106 R1). Content is
          // `n8 ; session=<uuid> ; workspace=<path> ; event=<...>`. Only the
          // `n8` sub-type is ours; ignore anything else on 777 (it's a shared
          // OSC number). Store the binding on the session so workspace capture
          // can annotate the pane with its durable n8 session id.
          const parts = content.split(';').map((p) => p.trim());
          if (parts[0] === 'n8') {
            const kv: Record<string, string> = {};
            for (const p of parts.slice(1)) {
              const i = p.indexOf('=');
              if (i !== -1) kv[p.substring(0, i).trim()] = p.substring(i + 1).trim();
            }
            if (kv.session) {
              const binding = {
                kind: 'nemesis8',
                sessionId: kv.session,
                workspace: kv.workspace || '',
                resume: `n8 resume ${kv.session}`
              };
              // Only emit on a real change (start/resume/attach all re-announce).
              const changed = !this.n8Binding || this.n8Binding.sessionId !== binding.sessionId;
              this.n8Binding = binding;
              if (changed) this.emit('n8-binding', binding);
            }
          }
        }
      }

      if (lastIndex > 0) {
        oscBuffer = oscBuffer.slice(lastIndex);
      }
      if (oscBuffer.length > 16384) {
        oscBuffer = oscBuffer.slice(-16384);
      }

      this.batcher?.write(chunk);
    });

    this.batcher.on('flush', (data: string) => {
      this.emit('data', data);
    });

    this.pty.onExit((e) => {
      if (!this.ended) {
        // fall back to default shell config if the shell exits within 1 sec with non zero exit code
        // this will inform users in case there are errors in the config instead of instant exit
        const runDuration = new Date().getTime() - this.initTimestamp;
        if (e.exitCode > 0 && runDuration < 1000) {
          const fallBackShellConfig = getFallBackShellConfig(shell, shellArgs, defaultShell, defaultShellArgs);
          if (fallBackShellConfig) {
            const msg = `
shell exited in ${runDuration} ms with exit code ${e.exitCode}
please check the shell config: ${JSON.stringify({shell, shellArgs}, undefined, 2)}
using fallback shell config: ${JSON.stringify(fallBackShellConfig, undefined, 2)}
`;
            console.warn(msg);
            this.batcher?.write(msg.replace(/\n/g, '\r\n'));
            this.init({
              uid,
              rows,
              cols,
              cwd,
              shell: fallBackShellConfig.shell,
              shellArgs: fallBackShellConfig.shellArgs,
              profile
            });
          } else {
            const msg = `
shell exited in ${runDuration} ms with exit code ${e.exitCode}
No fallback available, please check the shell config.
`;
            console.warn(msg);
            this.batcher?.write(msg.replace(/\n/g, '\r\n'));
          }
        } else {
          this.ended = true;
          this.emit('exit');
        }
      }
    });

    this.shell = shell;
  }

  exit() {
    this.destroy();
  }

  write(data: string) {
    if (this.pty) {
      this.pty.write(data);
    } else {
      console.warn('Warning: Attempted to write to a session with no pty');
    }
  }

  resize({cols, rows}: {cols: number; rows: number}) {
    // Every new request supersedes the delayed height step, even a no-op.
    if (this.resizeTimer) {
      clearTimeout(this.resizeTimer);
      this.resizeTimer = undefined;
    }
    const pty = this.pty;
    if (!pty || this.ended) {
      return;
    }
    // Track the last size accepted by this PTY (node-pty can queue calls during
    // startup). Seed from spawn dimensions, and reset for a replacement shell.
    const prev = this.resizePty === pty && this.lastResize ? this.lastResize : {cols: pty.cols, rows: pty.rows};
    this.resizePty = pty;
    this.lastResize = prev;
    if (prev.cols === cols && prev.rows === rows) {
      return;
    }
    // Preserve the idle-shell two-step workaround for ConPTY reflow during
    // quick layouts. The delay is a workaround, not an acknowledgement from
    // ConPTY: renderer resize ordering still matters for prompt duplication.
    const bothAxes = prev.cols !== cols && prev.rows !== rows;
    const idle = this.shellState?.state !== 'running';
    try {
      if (bothAxes && idle) {
        pty.resize(cols, prev.rows);
        this.lastResize = {cols, rows: prev.rows};
        this.resizeTimer = setTimeout(() => {
          this.resizeTimer = undefined;
          // A closed session or fallback shell must not receive the old size.
          if (this.ended || this.pty !== pty) return;
          try {
            pty.resize(cols, rows);
            this.lastResize = {cols, rows};
          } catch (_e) {
            /* pane closed between the two resize steps */
          }
        }, 50);
      } else {
        pty.resize(cols, rows);
        this.lastResize = {cols, rows};
      }
    } catch (_err) {
      const err = _err as {stack: any};
      console.error(err.stack);
    }
  }

  destroy() {
    if (this.pty) {
      try {
        this.pty.kill();
      } catch (_err) {
        const err = _err as {stack: any};
        console.error('exit error', err.stack);
      }
    } else {
      console.warn('Warning: Attempted to destroy a session with no pty');
    }
    this.emit('exit');
    this.ended = true;
  }
}
