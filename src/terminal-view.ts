import {plainText} from './paste';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';

export const terminalTheme = {
  background: '#0c0c0e', foreground: '#cdd6f4', cursor: '#f5e0dc', cursorAccent: '#0c0c0e',
  selectionBackground: '#585b7088', selectionInactiveBackground: '#585b7055',
  black: '#45475a', red: '#f38ba8', green: '#a6e3a1', yellow: '#f9e2af', blue: '#89b4fa', magenta: '#cba6f7', cyan: '#94e2d5', white: '#bac2de',
  brightBlack: '#6c7086', brightRed: '#f5a3ba', brightGreen: '#b9ecb5', brightYellow: '#fbebc6', brightBlue: '#a6c6fb', brightMagenta: '#dcc2fa', brightCyan: '#b0ebe1', brightWhite: '#f5f5ff',
};
/** The GPU renderer keeps full-screen CLIs smooth. Without WebGL, xterm keeps its DOM renderer. */
async function accelerate(terminal: Terminal) {
  try {
    const { WebglAddon } = await import('@xterm/addon-webgl');
    if (!terminal.element?.isConnected) return;
    const addon = new WebglAddon();
    // Windows drops contexts on sleep and driver resets; disposing returns to the DOM renderer.
    addon.onContextLoss(() => { addon.dispose(); terminal.element?.setAttribute('data-renderer', 'dom'); });
    terminal.loadAddon(addon); terminal.element?.setAttribute('data-renderer', 'webgl');
  } catch { terminal.element?.setAttribute('data-renderer', 'dom'); }
}

export function createTerminal(parent: HTMLElement, notice: (message: string) => void, buildNumber: number | null, confirmPaste: (message: string) => Promise<boolean> = async () => false, scrollback = 3000) {
  const terminal = new Terminal({
    cursorBlink: true, cursorInactiveStyle: 'outline', scrollback, allowProposedApi: false,
    fontFamily: '"MesloLGL Nerd Font Mono", "CaskaydiaCove Nerd Font Mono", "Cascadia Mono", Consolas, "Liberation Mono", monospace', fontSize: 13.5, lineHeight: 1.15,
    customGlyphs: true, rescaleOverlappingGlyphs: true, minimumContrastRatio: 1,
    windowsPty: buildNumber === null ? undefined : { backend: 'conpty', buildNumber }, theme: terminalTheme,
  });
  const fit = new FitAddon(); terminal.loadAddon(fit); terminal.open(parent); void accelerate(terminal);
  // Terminal output must not write the OS clipboard through OSC 52.
  terminal.parser.registerOscHandler(52, () => true);
  terminal.attachCustomKeyEventHandler(event => {
    if (event.type !== 'keydown' || event.isComposing || event.getModifierState('AltGraph')) return true;
    if (event.ctrlKey && event.key.toLowerCase() === 'v') return false; // Let the browser deliver a real paste event.
    if (event.ctrlKey && event.key.toLowerCase() === 'c' && terminal.hasSelection()) {
      event.preventDefault();
      void navigator.clipboard.writeText(terminal.getSelection()).catch(() => notice('Clipboard copy was unavailable.'));
      return false;
    }
    if (event.shiftKey && !event.ctrlKey && !event.altKey && event.key === 'Enter') {
      event.preventDefault(); terminal.input('\x1b\r', true); return false; // Alt+Enter sequence; verify with both CLIs on Windows.
    }
    return true;
  });
  let outputRevision=0;
  terminal.onWriteParsed(()=>outputRevision++);
  parent.addEventListener('paste', async event => {
    event.preventDefault(); event.stopImmediatePropagation();
    const text = plainText(event.clipboardData?.getData('text/plain') ?? '');
    if (!text) return;
    if (text.length > 256 * 1024) { notice('Paste exceeds the 256 KiB input limit.'); return; }
    await new Promise<void>(resolve=>terminal.write('',resolve));
    const revision=outputRevision;
    if (/[\r\n]/.test(text) && !terminal.modes.bracketedPasteMode) {
      if(!(await confirmPaste('This terminal has not enabled bracketed paste. Multiple lines may run as commands. Paste them?')))return;
      if(!parent.isConnected||revision!==outputRevision){notice('The terminal changed while confirming. Paste again after checking the prompt.');return;}
    }
    terminal.paste(text);
  }, true);
  return { terminal, fit };
}
