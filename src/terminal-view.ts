import {plainText} from './paste';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';

export function createTerminal(parent: HTMLElement, notice: (message: string) => void, buildNumber: number | null, confirmPaste: (message: string) => Promise<boolean> = async () => false, scrollback = 3000) {
  const terminal = new Terminal({ cursorBlink: false, scrollback, fontFamily: 'Consolas, "Liberation Mono", monospace', fontSize: 13, allowProposedApi: false, windowsPty: buildNumber === null ? undefined : { backend: 'conpty', buildNumber }, theme: { background: '#0e1217', foreground: '#c9d3df', cursor: '#9fd9bd', selectionBackground: '#304437' } });
  const fit = new FitAddon(); terminal.loadAddon(fit); terminal.open(parent);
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
