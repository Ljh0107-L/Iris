// Icons: Lucide line icons, plus custom glyphs for filled stop square and file-type badges.
import { useEffect, useRef } from 'react';
import {
  Activity, Archive, ArrowDown, ArrowUp, ArrowUpRight, Braces, Check, ChevronDown, ChevronLeft, ChevronRight,
  ChevronUp, CircleEllipsis, Clock, Code, Copy, Download, Ellipsis, ExternalLink, File, FileCode, FileDiff,
  FileImage, FileText, Folder, FolderOpen, FoldVertical, GitFork, Globe, History, KeyRound, ListChecks,
  ListTree, Maximize2, Menu, MessageCircleQuestion, MessageSquare, Minimize2, Moon, PanelLeft,
  PanelRight, Pause, Pencil, Pin, PinOff, Play, Plus, RefreshCw, Search, Server, Settings, SlidersHorizontal, SquarePen, SquareTerminal, StickyNote, Sun,
  Terminal, Trash2, TriangleAlert, WrapText, X,
} from 'lucide-react';
const LUCIDE = {
  sun: Sun, moon: Moon, plus: Plus, compose: SquarePen, pin: Pin, unpin: PinOff, search: Search, settings: Settings, terminal: SquareTerminal,
  folder: Folder, folderOpen: FolderOpen, chevronDown: ChevronDown, chevronRight: ChevronRight, chevronUp:
  ChevronUp, caretDown: ChevronDown, caretRight: ChevronRight, check: Check, arrowUp: ArrowUp, arrowUpRight:
  ArrowUpRight, panel: PanelRight, sidebar: PanelLeft, prompt: Terminal, file: StickyNote,
  x: X, alert: TriangleAlert, refresh: RefreshCw, server: Server, key: KeyRound, trash: Trash2, edit: Pencil, globe:
  Globe, more: Ellipsis, archive: Archive, back: ChevronLeft, compact: FoldVertical, copy: Copy, list: ListChecks,
  question: MessageCircleQuestion, arrowDown: ArrowDown, fileText: FileText, fileCode: FileCode,
  fileImage: FileImage, listTree: ListTree, externalLink: ExternalLink, code: Code, fileAny: File, maximize:
  Maximize2, minimize: Minimize2, rewind: History, fork: GitFork, fileDiff: FileDiff, terminalPanel:
  SquareTerminal, download: Download, chat: MessageSquare, wrap: WrapText, braces: Braces, activity: Activity,
  working: CircleEllipsis, clock: Clock, play: Play, pause: Pause, menu: Menu, parameters: SlidersHorizontal,
};

export function Icon({ name, size = 16, stroke = 1.75, className, style }) {
  const props = { className, style, 'aria-hidden': 'true' };
  if (name === 'fast' || name === 'ultrafast') {
    const bolt = 'M9.8 1.5 3.5 8.7h3.8l-1.2 5.8L12.6 7H8.7z';
    return <svg {...props} width={size} height={size} viewBox="0 0 16 16" fill="currentColor" stroke="currentColor" strokeWidth=".9" strokeLinejoin="round">
      {name === 'fast' ? <path d={bolt} /> : <g transform="scale(.83 1)"><path d={bolt} transform="translate(-2)" /><path d={bolt} transform="translate(5.5)" /></g>}
    </svg>;
  }
  // The sidebar toggle is drawn here: a wide rounded window with a short tick, on an 18-unit grid.
  if (name === 'sidebarToggle') {
    return <svg {...props} width={size} height={size} viewBox="0 0 18 18" fill="none" stroke="currentColor" strokeWidth={1.3} strokeLinecap="round"><rect x="1.15" y="2.65" width="15.7" height="12.7" rx="3" /><path d="M5.1 6.2v5.6" /></svg>;
  }
  if (name === 'map') {
    return <svg {...props} width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={stroke} strokeLinecap="round" strokeLinejoin="round"><rect x="3" y="4" width="7" height="6" rx="1.6" /><rect x="14" y="3" width="7" height="6" rx="1.6" /><rect x="14" y="15" width="7" height="6" rx="1.6" /><path d="M10 7h4" /><path d="M6.5 10v6a2 2 0 0 0 2 2H14" /></svg>;
  }
  if (name === 'stop') {
    return <svg {...props} width={size} height={size} viewBox="0 0 24 24" fill="currentColor"><path d="M8.5 7.5h7a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1z" /></svg>;
  }
  const Component = LUCIDE[name] ?? Ellipsis;
  return <Component {...props} size={size} strokeWidth={stroke} absoluteStrokeWidth={false} />;
}

// Iris's own mark: the >_ of the app icon in its rainbow, without the tile (the geometry of build/make-icon.py).
// On the welcome screen the underscore blinks, as a prompt's cursor does. By a timer: as an animation, even
// one of two steps, it kept the window's frame clock running for as long as the screen was shown.
const MARK_STOPS = [[0, '#ff5e57'], [0.2, '#ff9500'], [0.38, '#ffcc00'], [0.56, '#34c759'], [0.76, '#0a84ff'], [1, '#af52de']];
export function IrisMark({ size = 56, className = '' }) {
  const cursor = useRef(null);
  useEffect(() => {
    if (matchMedia('(prefers-reduced-motion: reduce)').matches) return undefined;
    const timer = setInterval(() => cursor.current?.classList.toggle('dim'), 600);
    return () => clearInterval(timer);
  }, []);
  return <svg className={`iris-mark ${className}`} width={size} height={size} viewBox="10.25 10 28 28" fill="none" strokeWidth="4.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <defs><linearGradient id="iris-mark-rainbow" gradientUnits="userSpaceOnUse" x1="0" y1="14.3" x2="0" y2="33.7">
      {MARK_STOPS.map(([offset, colour]) => <stop key={offset} offset={offset} stopColor={colour} />)}
    </linearGradient></defs>
    <path d="M14.5 16.5 22 24l-7.5 7.5" stroke="url(#iris-mark-rainbow)" />
    <path ref={cursor} className="iris-mark-cursor" d="M25.5 31.5H34" stroke="url(#iris-mark-rainbow)" />
  </svg>;
}
