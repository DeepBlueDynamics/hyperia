import React, {forwardRef, useState, useRef, useEffect} from 'react';

import type {TabProps} from '../../typings/hyper';
import rpc from '../rpc';
import {hideForCapture} from '../utils/hide-for-capture';
import {clearTabAutosave, getTabAutosave, TAB_AUTOSAVED_EVENT} from '../utils/tab-autosave';

import './tab.css';

const PICKER_EMOJIS = [
  '🌐',
  '📌',
  '⭐',
  '🔥',
  '🚀',
  '🧠',
  '💻',
  '🎮',
  '🍎',
  '🐱',
  '🦄',
  '🦖',
  '🐼',
  '👻',
  '👺',
  '🧟',
  '👾',
  '🌪️',
  '⚡',
  '🥑',
  '🍩',
  '🌵',
  '🎈'
];

// eslint-disable-next-line no-misleading-character-class
const EMOJI_REGEX = /^([\p{Extended_Pictographic}\u200d\uFE0F]+)\s*(.*)$/u;

const parseTabName = (name: string, isWeb?: boolean, hasCustomName?: boolean) => {
  if (!name) return {emoji: isWeb && !hasCustomName ? '🌐' : '', text: ''};
  const match = EMOJI_REGEX.exec(name);
  if (match) {
    return {emoji: match[1], text: match[2]};
  }
  return {emoji: isWeb && !hasCustomName ? '🌐' : '', text: name};
};

// Pinned tabs collapse to the first letter of every word ("Brilliant Peacock"
// → "BP"), keeping the tab's emoji beside them. Spread iterates code points so
// a leading non-BMP character survives the slice.
const tabInitials = (text: string) =>
  text
    .split(/\s+/)
    .filter(Boolean)
    .map((word) => [...word][0].toUpperCase())
    .join('');

const Tab = forwardRef<HTMLLIElement, TabProps>((props, ref) => {
  const {
    isActive,
    isFirst,
    isLast,
    borderColor,
    hasActivity,
    hasBell,
    agentStatus,
    tabName,
    description,
    isWebPane,
    webUrl,
    defaultProfile,
    dragOffset
  } = props;
  const [renaming, setRenaming] = useState(false);
  const [renameValue, setRenameValue] = useState('');
  const [pendingName, setPendingName] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  // Brief "Screenshot copied ✓" flash on the tab name after a tab screenshot.
  const [shotDone, setShotDone] = useState(false);
  const renamingRef = useRef(false);
  const inputRef = useRef<HTMLInputElement>(null);
  // Bumped each time an autosave of this tab lands; keys the indicator so the
  // pulse restarts even if a second save arrives mid-animation.
  const [savePulse, setSavePulse] = useState(0);
  const [pulsing, setPulsing] = useState(false);
  const isActiveRef = useRef(isActive);
  isActiveRef.current = isActive;

  useEffect(() => {
    const onSaved = (e: Event) => {
      // Active tab only: a pulse on a background tab would just be noise.
      if ((e as CustomEvent<{rootUid: string}>).detail?.rootUid === props.uid && isActiveRef.current) {
        setSavePulse((n) => n + 1);
        setPulsing(true);
      }
    };
    window.addEventListener(TAB_AUTOSAVED_EVENT, onSaved);
    return () => window.removeEventListener(TAB_AUTOSAVED_EVENT, onSaved);
  }, [props.uid]);

  useEffect(() => {
    if (renaming && inputRef.current) {
      inputRef.current.focus();
      inputRef.current.select();
    }
  }, [renaming]);

  // Activate on pointer-down rather than on click. A browser tab strip puts the
  // page on screen the instant you press a tab, so when you then drag that tab
  // to reorder it you are looking at the page you are carrying. Selecting on
  // release meant the whole drag happened while the *previous* tab's page was
  // still displayed, and the page only appeared once you let go.
  //
  // The close button and the rename editor live inside the same <li>, and a
  // press on either must not steal the selection.
  const handleMouseDown = (event: React.MouseEvent) => {
    if (event.button !== 0 || renaming) {
      return;
    }
    if ((event.target as Element).closest?.('.tab_icon, .tab_renameContainer')) {
      return;
    }
    if (!props.isActive) {
      props.onSelect();
    }
  };

  const handleMouseUp = (event: React.MouseEvent) => {
    const isMiddleClick = event.nativeEvent.which === 2;

    if (isMiddleClick) {
      props.onClose();
    }
  };

  const startRename = () => {
    // No renaming while pinned — unpin, rename, repin. The pinned initials are
    // a temporary display form; keeping the editor out avoids confusing the
    // initials for the real (unchanged) name.
    if (props.isPinned) {
      return;
    }
    const currentName = pendingName ?? (tabName || description || props.text) ?? '';
    const parsed = parseTabName(currentName, isWebPane);

    let finalEmoji = parsed.emoji;
    if (parsed.emoji === '🌐' || !parsed.emoji) {
      const randomIndex = Math.floor(Math.random() * PICKER_EMOJIS.length);
      finalEmoji = PICKER_EMOJIS[randomIndex];
    }

    setRenameValue(`${finalEmoji} ${parsed.text}`.trim());
    setPendingName(null);
    renamingRef.current = true;
    setRenaming(true);
  };

  const handleDoubleClick = (event: React.MouseEvent) => {
    // A double-click inside the editor selects a word; it must not restart
    // the rename (which resets the text and re-rolls the emoji).
    if (renamingRef.current) return;
    event.preventDefault();
    event.stopPropagation();
    startRename();
  };

  const handleRenameSubmit = () => {
    if (!renamingRef.current) return;
    renamingRef.current = false;
    const value = renameValue.trim();
    if (props.onDescribe && value) {
      setPendingName(value);
      props.onDescribe(value);
    }
    setRenaming(false);
  };

  const handleRenameKey = (e: React.KeyboardEvent) => {
    e.stopPropagation();
    if (e.key === 'Enter') handleRenameSubmit();
    if (e.key === 'Escape') {
      renamingRef.current = false;
      setRenaming(false);
    }
  };

  // Screenshot this tab's whole pane area — every terminal pane WITH its header
  // band, plus any web panes composited in — and copy the PNG to the clipboard,
  // saving a copy under ~/.hyperia/snapshots. Only the active tab's term group
  // is painted (inactive ones are parked offscreen at left:-9999em), so a
  // background tab is activated first — a human-initiated menu action, so moving
  // the view is expected.
  //
  // The base is the renderer's own capturePage (via 'term:capture'), which gets
  // terminals + pane header bands but NOT native web-pane content (a
  // WebContentsView isn't part of the renderer paint — its area is blank). So we
  // pull each on-screen web pane's pixels + bounds from main and paint them into
  // place on a canvas. Scale factor comes from the base image itself (capturePage
  // returns physical pixels), so it's correct on HiDPI too.
  const captureTabScreenshot = async () => {
    try {
      if (!props.isActive) {
        props.onSelect();
        // Let the newly-activated term group paint before we grab it.
        await new Promise((r) => setTimeout(r, 250));
      }
      const el = document.querySelector('.terms_termGroupActive');
      if (!el) return;
      const r = el.getBoundingClientRect();
      if (r.width < 1 || r.height < 1) return;
      /* eslint-disable @typescript-eslint/no-var-requires */
      const {ipcRenderer, clipboard, nativeImage, webFrame} = require('electron');
      // getBoundingClientRect is CSS px; capturePage + native web-pane bounds are
      // window DIPs — scale by the page zoom (Linux boots at 1.2).
      const zoom = webFrame.getZoomFactor() || 1;
      const rectDip = {x: r.left * zoom, y: r.top * zoom, width: r.width * zoom, height: r.height * zoom};
      // Hide any hovered DOM tooltips that hang into the active tab rect before capturing.
      const tooltips = document.querySelectorAll<HTMLElement>(
        '.terms_termGroupActive .term_tooltip, .terms_termGroupActive .pane-band-tooltip, .tabs_newTab_tooltip'
      );
      const baseURL: string | null = await hideForCapture(tooltips, () =>
        ipcRenderer.invoke('term:capture', {rect: rectDip})
      );
      if (!baseURL) return;

      // Composite native web-pane content over the blank areas of the base.
      let webPanes: Array<{
        uid: string;
        bounds: {x: number; y: number; width: number; height: number};
        dataURL: string;
      }> = [];
      try {
        webPanes = (await ipcRenderer.invoke('web-panes:capture-for-window')) || [];
      } catch {
        webPanes = [];
      }
      // Keep only panes that overlap THIS tab's rect (drops other tabs' panes).
      const overlapping = webPanes.filter(
        (w) =>
          w.bounds.x < rectDip.x + rectDip.width &&
          w.bounds.x + w.bounds.width > rectDip.x &&
          w.bounds.y < rectDip.y + rectDip.height &&
          w.bounds.y + w.bounds.height > rectDip.y
      );

      let finalURL = baseURL;
      if (overlapping.length > 0) {
        const load = (src: string) =>
          new Promise<HTMLImageElement>((resolve, reject) => {
            const im = new Image();
            im.onload = () => resolve(im);
            im.onerror = reject;
            im.src = src;
          });
        try {
          const baseImg = await load(baseURL);
          // capturePage returns PHYSICAL pixels; naturalWidth / requested DIP
          // width is the device scale factor — composite in that same space.
          const sf = baseImg.naturalWidth / rectDip.width || 1;
          const canvas = document.createElement('canvas');
          canvas.width = baseImg.naturalWidth;
          canvas.height = baseImg.naturalHeight;
          const ctx = canvas.getContext('2d');
          if (ctx) {
            ctx.drawImage(baseImg, 0, 0);
            for (const w of overlapping) {
              try {
                const wImg = await load(w.dataURL);
                ctx.drawImage(
                  wImg,
                  (w.bounds.x - rectDip.x) * sf,
                  (w.bounds.y - rectDip.y) * sf,
                  w.bounds.width * sf,
                  w.bounds.height * sf
                );
              } catch {
                /* skip a pane image that won't load */
              }
            }
            finalURL = canvas.toDataURL('image/png');
          }
        } catch {
          finalURL = baseURL; // compositing failed — fall back to the base shot
        }
      }

      const img = nativeImage.createFromDataURL(finalURL);
      if (!img || img.isEmpty()) return;
      clipboard.writeImage(img);
      // Confirm the capture: flash "Screenshot copied ✓" in place of the tab name.
      setShotDone(true);
      setTimeout(() => setShotDone(false), 1600);
      try {
        const fs = require('fs');
        const os = require('os');
        const path = require('path');
        const dir = path.join(os.homedir(), '.hyperia', 'snapshots');
        fs.mkdirSync(dir, {recursive: true});
        const rawName = (pendingName ?? (tabName || description || props.text) ?? 'tab').trim();
        const name =
          String(rawName)
            .replace(/[^\w.-]+/g, '_')
            .slice(0, 40) || 'tab';
        fs.writeFileSync(path.join(dir, `tabshot-${name}-${Date.now()}.png`), img.toPNG());
      } catch (saveErr) {
        // clipboard copy already succeeded; disk save is best-effort
        console.error('[tab] screenshot save failed:', saveErr);
      }
      /* eslint-enable @typescript-eslint/no-var-requires */
    } catch (err) {
      console.error('[tab] screenshot failed:', err);
    }
  };

  const handleContextMenu = (event: React.MouseEvent) => {
    event.preventDefault();
    event.stopPropagation();
    /* eslint-disable @typescript-eslint/no-var-requires */
    const remote = require('@electron/remote');
    const {Menu, MenuItem} = remote;
    const {clipboard} = require('electron');
    const menu = new Menu();

    menu.append(
      new MenuItem({
        label: 'Rename',
        // Disabled rather than hidden while pinned, so the "unpin to rename"
        // affordance stays discoverable.
        enabled: !props.isPinned,
        click: () => {
          startRename();
        }
      })
    );

    // Only offer the revert when the human actually typed a custom name —
    // agent/auto tab names (manualTabName=false) shouldn't show it. It's a
    // rename-class action, so it sits out while the tab is pinned too.
    if ((props.manualTabName || pendingName) && !props.isPinned) {
      menu.append(
        new MenuItem({
          label: 'Use Automatic Name',
          click: () => {
            setPendingName('');
            if (props.onDescribe) {
              props.onDescribe('');
            }
          }
        })
      );
    }

    menu.append(
      new MenuItem({
        label: 'Copy tab name + ID',
        click: () => {
          const name = (pendingName ?? (tabName || description || props.text) ?? 'Tab').trim();
          const shortId = props.uid.replace(/-/g, '').slice(0, 8);
          void clipboard.writeText(`Hyperia Tab: ${name} (${shortId})`);
          setCopied(true);
          setTimeout(() => setCopied(false), 1000);
        }
      })
    );

    menu.append(
      new MenuItem({
        label: 'Screenshot',
        click: () => void captureTabScreenshot()
      })
    );

    if (props.isWebPane) {
      menu.append(new MenuItem({type: 'separator'}));
      menu.append(
        new MenuItem({
          label: 'Reload',
          click: () => rpc.emit('web-pane-reload', props.uid)
        })
      );
      if (props.webUrl) {
        menu.append(
          new MenuItem({
            label: 'Copy URL',
            click: () => void clipboard.writeText(props.webUrl!)
          })
        );
      }
      menu.append(
        new MenuItem({
          label: 'Show Page Title',
          type: 'checkbox',
          checked: !props.disableTitleInheritance,
          click: () => {
            if (props.onToggleTitleInheritance) {
              props.onToggleTitleInheritance();
            }
          }
        })
      );
    }

    menu.append(new MenuItem({type: 'separator'}));
    menu.append(
      new MenuItem({
        label: props.isPinned ? 'Unpin Tab' : 'Pin Tab',
        click: () => props.onPin?.()
      })
    );
    menu.append(
      new MenuItem({
        // Tab-scoped workspace save (#183) — opens the styled confirm with
        // the name pre-filled from the tab and the resume-once checklist.
        label: 'Save Tab…',
        click: () => {
          const defaultName = (pendingName ?? (tabName || description || props.text) ?? 'Tab').trim();
          window.dispatchEvent(
            new CustomEvent('hyperia-save-tab-workspace', {detail: {rootUid: props.uid, defaultName}})
          );
        }
      })
    );

    const autosaved = getTabAutosave(props.uid);
    if (autosaved) {
      menu.append(
        new MenuItem({
          label: `Autosave “${autosaved.name}”`,
          type: 'checkbox',
          checked: true,
          click: () => clearTabAutosave(props.uid)
        })
      );
    }

    menu.append(new MenuItem({type: 'separator'}));
    menu.append(new MenuItem({label: 'Close', click: () => props.onClose()}));

    menu.popup();
    /* eslint-enable @typescript-eslint/no-var-requires */
  };

  // Clear pendingName once Redux state has caught up to the committed rename.
  useEffect(() => {
    if (pendingName !== null && (tabName === pendingName || description === pendingName)) {
      setPendingName(null);
    }
  }, [tabName, description, pendingName]);

  const isFirstRun = !defaultProfile;
  const rawText = pendingName ?? (tabName || description || props.text) ?? '';
  const parsed = parseTabName(rawText, isWebPane);
  // Optimistically show pendingName to avoid any flicker while Redux propagates.
  const displayText = shotDone ? 'Screenshot copied ✓' : copied ? 'Copied ✓' : isFirstRun ? 'untitled' : parsed.text;
  const isPinned = !!props.isPinned;
  // A pinned tab shrinks to its initials (emoji kept); the full name moves to
  // the hover tooltip.
  const shownText = isPinned && !copied && !shotDone && !isFirstRun ? tabInitials(displayText) : displayText;

  // Agent dot color
  const agentDotColor = agentStatus?.working
    ? '#ff3333'
    : agentStatus?.connected && agentStatus.humanPercent !== undefined && agentStatus.humanPercent < 100
      ? '#ffaa00'
      : agentStatus?.connected
        ? '#00ff64'
        : null;

  const paneColors = props.paneColors || [];
  const indicatorColor =
    paneColors.length === 0
      ? 'var(--text-info)'
      : paneColors.length === 1
        ? paneColors[0]
        : `linear-gradient(to right, ${paneColors.join(', ')})`;

  return (
    <>
      <li
        onClick={props.onClick}
        onMouseDown={handleMouseDown}
        onContextMenu={handleContextMenu}
        // Not while renaming: a press-and-drag in the input would drag the tab
        // instead of selecting text, and the blur ends the rename.
        draggable={!isPinned && !renaming}
        onDragStart={props.onDragStart}
        onDragEnd={props.onDragEnd}
        style={{
          borderColor,
          // Slide this tab aside to open the gap the dragged tab will drop into.
          // A transform, so it never disturbs layout or the strip's scrollWidth.
          transform: dragOffset ? `translateX(${dragOffset}px)` : undefined
        }}
        className={`tab_tab ${isFirst ? 'tab_first' : ''} ${isActive ? 'tab_active' : ''} ${
          isFirst && isActive ? 'tab_firstActive' : ''
        } ${hasActivity ? 'tab_hasActivity' : ''} ${hasBell && !isActive ? 'tab_attention' : ''} ${
          isWebPane ? 'tab_webPane' : ''
        } ${isFirstRun ? 'tab_firstRun' : ''} ${props.isDragging ? 'tab_dragging' : ''} ${
          props.isDragSource ? 'tab_dragSource' : ''
        } ${isPinned ? 'tab_pinned' : ''} ${renaming ? 'tab_renaming' : ''}`}
        ref={ref}
      >
        <div
          key={savePulse}
          className={`tab_activeIndicator ${pulsing && isActive ? 'tab_autosavePulse' : ''} ${
            isActive ? '' : 'hy-tab-indicatorDim'
          }`}
          onAnimationEnd={() => setPulsing(false)}
          style={{
            background: indicatorColor,
            // Glow colour for the autosave pulse: the tab's (first) pane colour.
            ['--tab-pulse-color' as any]: paneColors[0] || 'var(--text-info)'
          }}
        />
        {isActive && <div className="tab_uplight" style={{background: indicatorColor}} />}
        {props.customChildrenBefore}
        <span
          className={`tab_text ${isLast ? 'tab_textLast' : ''} ${isActive ? 'tab_textActive' : ''}`}
          onMouseUp={handleMouseUp}
        >
          {agentDotColor && (
            <span
              className={`tab_agentDot ${agentStatus?.working ? 'tab_agentDotPulse' : ''}`}
              style={{backgroundColor: agentDotColor}}
            />
          )}
          <span
            title={isPinned ? parsed.text || props.text : props.text !== displayText ? props.text : ''}
            className={`tab_textInner ${isActive ? 'tab_textInnerActive' : ''} ${renaming ? 'tab_textInnerRenaming' : ''}`}
            onDoubleClick={handleDoubleClick}
          >
            {hasBell && !renaming && <span className="tab_bell">🔔</span>}
            {renaming ? (
              <div className="tab_renameContainer">
                <input
                  ref={inputRef}
                  className="tab_renameInput"
                  // Size to the full name so nothing is clipped while editing.
                  style={{width: `${Math.max(renameValue.length + 3, 12)}ch`}}
                  value={renameValue}
                  onChange={(e) => setRenameValue(e.target.value)}
                  onKeyDown={handleRenameKey}
                  onBlur={handleRenameSubmit}
                />
                <div className="tab_emojiPicker">
                  {PICKER_EMOJIS.map((emoji) => (
                    <span
                      key={emoji}
                      className="tab_pickerEmoji"
                      onMouseDown={(e) => {
                        e.preventDefault();
                        const {text} = parseTabName(renameValue, isWebPane);
                        setRenameValue(`${emoji} ${text}`.trim());
                        inputRef.current?.focus();
                      }}
                    >
                      {emoji}
                    </span>
                  ))}
                </div>
              </div>
            ) : (
              <span className="tab_textContent">
                {parsed.emoji ? <span className="tab_webIcon">{parsed.emoji}</span> : null}
                {isWebPane ? (
                  <span className="tab_webUrl" title={webUrl}>
                    {shownText}
                  </span>
                ) : (
                  <span className="tab_label">{shownText}</span>
                )}
              </span>
            )}
          </span>
        </span>
        {/* Browser-style: a pinned tab has no close button (middle-click still closes). */}
        {!isPinned && (
          <i className="tab_icon" onClick={props.onClose}>
            <svg className="tab_shape">
              <use xlinkHref="./renderer/assets/icons.svg#close-tab" />
            </svg>
          </i>
        )}
        {props.customChildren}
      </li>

      <style jsx>{`
        .tab_tab {
          color: var(--text-secondary);
          list-style-type: none;
          flex: 1 1 auto;
          min-width: 120px;
          max-width: 260px;
          position: relative;
          background: var(--bg-secondary);
          border-right: 0.5px solid var(--border-neutral);
          -webkit-app-region: no-drag;
          cursor: grab;
          font-family: var(--font-sans);
          font-size: 11px;
          font-weight: 400;
        }

        /* A pinned tab shrinks to comfortably fit its initials: no flex growth,
           no close-button gutter, content-sized width. */
        .tab_pinned {
          flex: 0 0 auto;
          min-width: 0;
          max-width: none;
          cursor: default;
        }
        .tab_pinned:active {
          cursor: default;
        }
        /* While renaming, the tab grows to fit the whole name. */
        .tab_renaming {
          flex: 0 0 auto;
          max-width: none;
        }
        .tab_textInnerRenaming {
          display: flex;
          align-items: center;
          justify-content: center;
        }

        .tab_pinned .tab_text {
          width: auto;
          padding-left: 12px;
          padding-right: 12px;
        }
        .tab_pinned .tab_textInner {
          padding: 0;
        }

        .tab_activeIndicator {
          position: absolute;
          top: 0;
          left: 0;
          right: 0;
          height: 2px;
          transition: opacity 0.15s ease;
          pointer-events: none;
        }

        /* An autosave of this tab just landed: the line briefly swells to double
           height and saturates, then settles back. Transform + filter only, so
           nothing reflows. */
        .tab_autosavePulse {
          transform-origin: top;
          animation: tab-autosave-pulse 1.2s ease-out;
        }

        /* The tints are pastel and the line is thin, so saturation alone barely
           reads: push saturation hard, lift brightness, and add a soft glow in
           the tab's own colour, held briefly at the peak. */
        @keyframes tab-autosave-pulse {
          0% {
            transform: scaleY(1);
            filter: saturate(1) brightness(1);
            box-shadow: 0 0 0 0 transparent;
          }
          20%,
          50% {
            transform: scaleY(2);
            filter: saturate(3.5) brightness(1.5);
            box-shadow: 0 0 6px 1px var(--tab-pulse-color);
          }
          100% {
            transform: scaleY(1);
            filter: saturate(1) brightness(1);
            box-shadow: 0 0 0 0 transparent;
          }
        }

        @media (prefers-reduced-motion: reduce) {
          .tab_autosavePulse {
            animation-name: tab-autosave-pulse-still;
          }
          @keyframes tab-autosave-pulse-still {
            20%,
            50% {
              filter: saturate(3.5) brightness(1.5);
              box-shadow: 0 0 6px 1px var(--tab-pulse-color);
            }
          }
        }

        .tab_tab:active {
          cursor: grabbing;
        }

        /* On while any tab in the strip is being dragged. The slide is what makes
           the reorder readable — tabs move aside to show where the drop lands.

           Do NOT add pointer-events:none here. It looks right — the tabs are
           sliding under the cursor, so making them transparent to hit-testing
           seems tidy — but applying it to the drag source as dragstart fires
           makes Chromium abort the drag immediately: you get dragstart followed
           straight by dragend, no dragover, and tabs stop moving altogether.
           It is also unnecessary. tabs.tsx derives the drop index from the
           pointer's clientX against a snapshot taken at dragstart, never from
           the element under the cursor, and its handlers sit on the <ul>, which
           receives these events by bubbling whatever they hit first. */
        .tab_dragging {
          transition: transform 150ms cubic-bezier(0.2, 0, 0, 1);
        }

        /* The tab being carried. The OS draws the drag image under the cursor;
           this is the hole it left, dimmed so it reads as a placeholder. */
        .tab_dragSource {
          opacity: 0.4;
        }

        .tab_tab:hover {
          color: var(--text-primary);
          background: var(--bg-tertiary);
        }

        .tab_first {
        }

        .tab_firstActive {
        }

        .tab_active {
          color: var(--text-primary);
          background: var(--bg-primary);
          font-weight: 500;
          /* Own stacking context so the uplight sits above the background, below the text. */
          isolation: isolate;
        }

        /* Uplight: the tab's colour strip washes faintly up from a hidden source
           below the tab, brightest at the bottom centre. */
        .tab_uplight {
          position: absolute;
          inset: 0;
          z-index: -1;
          pointer-events: none;
          opacity: 0.18;
          -webkit-mask-image: radial-gradient(130% 150% at 50% 120%, #000 0%, rgba(0, 0, 0, 0.5) 38%, transparent 72%);
          mask-image: radial-gradient(130% 150% at 50% 120%, #000 0%, rgba(0, 0, 0, 0.5) 38%, transparent 72%);
        }
        .tab_active:hover {
          color: var(--text-primary);
          background: var(--bg-primary);
        }

        .tab_webPane {
          background: var(--bg-secondary);
          border-right-color: var(--border-neutral);
        }
        .tab_webPane:hover {
          background: var(--bg-tertiary);
        }
        .tab_webPane.tab_active {
          background: var(--bg-primary);
          color: var(--text-primary);
          font-weight: 500;
        }
        .tab_webPane.tab_active:hover {
          background: var(--bg-primary);
        }

        .tab_hasActivity {
          color: #50e3c2;
        }

        .tab_hasActivity:hover {
          color: #50e3c2;
        }

        /* A background tab with a pending consent/attention prompt pulses so the
           user notices a toast they can't see in the active tab. */
        .tab_attention {
          animation: tabAttention 1.1s ease-in-out infinite;
        }

        @keyframes tabAttention {
          0%,
          100% {
            background: var(--bg-secondary);
          }
          50% {
            background: var(--info-bg, rgba(0, 170, 255, 0.22));
          }
        }

        .tab_firstRun .tab_textContent {
          font-style: italic;
          color: var(--text-tertiary) !important;
        }

        .tab_text {
          transition: color 0.2s ease;
          height: 34px;
          display: flex;
          align-items: center;
          width: 100%;
          position: relative;
          overflow: hidden;
          padding-left: 8px;
          padding-right: 28px;
          box-sizing: border-box;
        }

        .tab_renameInput {
          background: rgba(0, 20, 40, 0.6);
          border: 1px solid rgba(0, 150, 255, 0.3);
          border-radius: 3px;
          color: #cef;
          font-size: 12px;
          padding: 1px 6px;
          outline: none;
          max-width: 60vw;
          text-align: center;
          font-family: inherit;
        }

        .tab_renameInput:focus {
          border-color: rgba(0, 170, 255, 0.5);
          box-shadow: 0 0 6px rgba(0, 140, 255, 0.25);
        }

        .tab_bell {
          flex-shrink: 0;
          font-size: 10px;
          margin-right: 4px;
          animation: tab-bell-ring 0.6s ease;
        }

        @keyframes tab-bell-ring {
          0%,
          100% {
            transform: rotate(0deg);
          }
          20% {
            transform: rotate(14deg);
          }
          40% {
            transform: rotate(-14deg);
          }
          60% {
            transform: rotate(8deg);
          }
          80% {
            transform: rotate(-8deg);
          }
        }

        /* Flex row: the bell and icons keep their size and only the name
           shrinks with an ellipsis. As an inline-flex box the whole name
           was swapped for "…" once the bell made it overflow. */
        .tab_textInner {
          display: flex;
          align-items: center;
          justify-content: center;
          padding: 0 12px;
          text-align: center;
          text-overflow: ellipsis;
          white-space: nowrap;
          overflow: hidden;
          flex: 1;
          line-height: 34px;
          min-width: 0;
        }

        .tab_textInnerActive {
          overflow: hidden;
        }

        .tab_textContent {
          display: flex;
          align-items: center;
          min-width: 0;
          overflow: hidden;
        }

        .tab_label {
          overflow: hidden;
          text-overflow: ellipsis;
          white-space: nowrap;
          min-width: 0;
        }

        .tab_webIcon {
          font-size: 10px;
          margin-right: 4px;
          vertical-align: middle;
          opacity: 0.7;
          flex-shrink: 0;
        }

        .tab_webUrl {
          overflow: hidden;
          text-overflow: ellipsis;
          white-space: nowrap;
          font-size: 11px;
          opacity: 0.75;
          max-width: 100%;
          min-width: 0;
          display: block;
        }

        .tab_webUrlScroll {
          animation: tab-web-scroll 8s ease-in-out 1.5s infinite alternate;
        }

        @keyframes tab-web-scroll {
          0%,
          20% {
            transform: translateX(0);
          }
          80%,
          100% {
            transform: translateX(calc(-100% + 80px));
          }
        }

        .tab_textInnerActive .tab_textContent {
          animation: none;
        }

        @keyframes tab-scroll {
          0%,
          20% {
            transform: translateX(0);
          }
          80%,
          100% {
            transform: translateX(var(--scroll-distance));
          }
        }

        .tab_agentDot {
          position: absolute;
          left: 8px;
          top: 50%;
          transform: translateY(-50%);
          width: 8px;
          height: 8px;
          border-radius: 50%;
          z-index: 1;
        }

        .tab_agentDotPulse {
          animation: tab-agent-pulse 1.5s ease-in-out infinite;
        }

        @keyframes tab-agent-pulse {
          0%,
          100% {
            opacity: 1;
            transform: translateY(-50%) scale(1);
          }
          50% {
            opacity: 0.6;
            transform: translateY(-50%) scale(1.3);
          }
        }

        .tab_icon {
          transition:
            opacity 0.2s ease,
            color 0.2s ease,
            transform 0.25s ease,
            background-color 0.1s ease;
          cursor: pointer;
          pointer-events: none;
          position: absolute;
          right: 7px;
          top: 10px;
          display: inline-block;
          width: 14px;
          height: 14px;
          border-radius: 100%;
          color: #e9e9e9;
          opacity: 0;
          transform: scale(0.95);
        }

        .tab_icon:hover {
          background-color: rgba(255, 255, 255, 0.13);
          color: #fff;
        }

        .tab_icon:active {
          background-color: rgba(255, 255, 255, 0.1);
          color: #909090;
        }

        .tab_tab:hover .tab_icon {
          opacity: 1;
          transform: none;
          pointer-events: all;
        }

        .tab_shape {
          position: absolute;
          left: 4px;
          top: 4px;
          width: 6px;
          height: 6px;
          vertical-align: middle;
          fill: currentColor;
          shape-rendering: crispEdges;
        }

        .tab_renameContainer {
          position: relative;
          display: flex;
          flex-direction: column;
          align-items: center;
          width: 100%;
          z-index: 1000;
        }

        .tab_emojiPicker {
          position: absolute;
          top: calc(100% + 4px);
          left: 50%;
          transform: translateX(-50%);
          display: flex;
          flex-wrap: wrap;
          gap: 4px;
          background: var(--bg-secondary);
          border: 0.5px solid var(--border-neutral);
          border-radius: 6px;
          padding: 6px;
          width: 180px;
          max-height: 100px;
          overflow-y: auto;
          box-shadow: 0 4px 12px rgba(0, 0, 0, 0.5);
          justify-content: center;
        }

        .tab_pickerEmoji {
          font-size: 14px;
          cursor: pointer;
          padding: 2px;
          border-radius: 4px;
          transition:
            background 0.15s,
            transform 0.1s;
          user-select: none;
        }

        .tab_pickerEmoji:hover {
          background: var(--border-neutral);
          transform: scale(1.2);
        }

        .tab_pickerEmoji:active {
          transform: scale(0.95);
        }
      `}</style>
    </>
  );
});

Tab.displayName = 'Tab';

export default Tab;
