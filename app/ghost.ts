// Routes the `open-ghost` IPC to opening a native Hyperia Ghost / TUI picker
// tab (replaces both the legacy BrowserWindow and the legacy /shell HTML app).

import {app, BrowserWindow, ipcMain} from 'electron';

export function initHyperia() {
  ipcMain.on('open-ghost', () => {
    const win = BrowserWindow.getFocusedWindow();
    const rpc = (win as unknown as {rpc?: {emit: (channel: string, data: unknown) => void}} | null)?.rpc;
    if (win && rpc) {
      rpc.emit('termgroup add req', {profile: 'picker'});
      return;
    }

    (app as unknown as {createWindow?: () => BrowserWindow}).createWindow?.();
  });
}
