import { useCallback, useEffect, useRef, useState } from 'react';
import { FitAddon } from '@xterm/addon-fit';
import { Terminal } from '@xterm/xterm';
import { token } from '../api';

export interface TerminalPrompt {
  text: string;
  seq: number;
}

interface TerminalPanelProps {
  open: boolean;
  prompt: TerminalPrompt | null;
  onClose: () => void;
}

const MIN_HEIGHT = 140;
const DEFAULT_HEIGHT = 280;

export function TerminalPanel({ open, prompt, onClose }: TerminalPanelProps) {
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const pendingRef = useRef<string | null>(null);
  const lastSeqRef = useRef<number>(0);

  const [height, setHeight] = useState(DEFAULT_HEIGHT);
  const [status, setStatus] = useState<'connecting' | 'connected' | 'closed' | 'no-token'>(
    'connecting',
  );
  const [session, setSession] = useState(0);

  const fitAndResize = useCallback(() => {
    const term = termRef.current;
    const fit = fitRef.current;
    const ws = wsRef.current;
    if (!term || !fit) return;
    try {
      fit.fit();
    } catch {
      return;
    }
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ cols: term.cols, rows: term.rows }));
    }
  }, []);

  useEffect(() => {
    const container = bodyRef.current;
    if (!container) return;

    const term = new Terminal({
      cursorBlink: true,
      fontFamily:
        '"Geist Mono", ui-monospace, "SF Mono", SFMono-Regular, Menlo, Consolas, monospace',
      fontSize: 12.5,
      theme: {
        background: '#050607',
        foreground: '#ECEEF0',
        cursor: '#76B900',
        selectionBackground: 'rgba(36, 143, 255, 0.35)',
      },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(container);
    termRef.current = term;
    fitRef.current = fit;

    if (!token) {
      setStatus('no-token');
      term.writeln('Missing session token. Open the URL printed by ferrosql-lineage at startup.');
      return () => {
        term.dispose();
        termRef.current = null;
        fitRef.current = null;
      };
    }

    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = new WebSocket(`${proto}//${window.location.host}/api/ws?token=${encodeURIComponent(token)}`);
    ws.binaryType = 'arraybuffer';
    wsRef.current = ws;
    setStatus('connecting');

    const encoder = new TextEncoder();

    const onData = term.onData((data) => {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(encoder.encode(data));
      }
    });

    ws.onopen = () => {
      setStatus('connected');
      fitAndResize();
      if (pendingRef.current !== null) {
        ws.send(JSON.stringify({ ask: pendingRef.current }));
        pendingRef.current = null;
      }
      term.focus();
    };

    ws.onmessage = (ev) => {
      if (ev.data instanceof ArrayBuffer) {
        term.write(new Uint8Array(ev.data));
      } else if (typeof ev.data === 'string') {
        term.write(ev.data);
      }
    };

    ws.onclose = () => {
      setStatus('closed');
    };

    ws.onerror = () => {
      setStatus('closed');
    };

    const observer = new ResizeObserver(() => {
      fitAndResize();
    });
    observer.observe(container);

    return () => {
      observer.disconnect();
      onData.dispose();
      ws.close();
      wsRef.current = null;
      term.dispose();
      termRef.current = null;
      fitRef.current = null;
    };
  }, [session, fitAndResize]);

  useEffect(() => {
    if (!open) return;
    const raf = requestAnimationFrame(() => {
      fitAndResize();
      termRef.current?.focus();
    });
    return () => cancelAnimationFrame(raf);
  }, [open, fitAndResize]);

  useEffect(() => {
    if (!prompt || prompt.seq === lastSeqRef.current) return;
    lastSeqRef.current = prompt.seq;
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      // as text: the server strips control characters before the terminal sees it
      ws.send(JSON.stringify({ ask: prompt.text }));
      termRef.current?.focus();
    } else {
      pendingRef.current = prompt.text;
    }
  }, [prompt]);

  const handleResizeStart = (e: React.PointerEvent<HTMLDivElement>) => {
    e.preventDefault();
    const startY = e.clientY;
    const startH = height;
    const maxH = Math.max(MIN_HEIGHT, Math.floor(window.innerHeight * 0.65));
    const onMove = (ev: PointerEvent) => {
      const next = Math.min(maxH, Math.max(MIN_HEIGHT, startH + (startY - ev.clientY)));
      setHeight(next);
    };
    const onUp = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
  };

  return (
    <section
      className="term-panel"
      style={{ height }}
      hidden={!open}
      aria-label="Terminal"
    >
      <div
        className="term-resizer"
        onPointerDown={handleResizeStart}
        role="separator"
        aria-orientation="horizontal"
        aria-label="Resize terminal"
      />
      <div className="term-head">
        <div className="term-dots" aria-hidden="true">
          <i />
          <i />
          <i />
        </div>
        <div className="term-title">
          <span className="sub">terminal</span>
          <span className={`live-dot live-${status}`} aria-hidden="true" />
          <span className={`term-status status-${status}`}>{status}</span>
        </div>
        <div className="term-actions">
          <button
            type="button"
            className="btn-quiet"
            onClick={() => setSession((s) => s + 1)}
            disabled={status === 'no-token'}
          >
            Restart
          </button>
          <button type="button" className="btn-quiet" onClick={onClose}>
            Hide
          </button>
        </div>
      </div>
      <div ref={bodyRef} className="term-body" />
    </section>
  );
}
