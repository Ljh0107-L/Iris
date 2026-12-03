// Icons: Lucide line icons, plus custom glyphs for filled stop square and file-type badges.
import {
  Activity, Archive, ArrowDown, ArrowUp, ArrowUpRight, Braces, Check, ChevronDown, ChevronLeft, ChevronRight,
  ChevronUp, CircleDot, CircleEllipsis, Clock, Code, Copy, Download, Ellipsis, ExternalLink, Eye, File, FileCode, FileDiff,
  FileImage, FileText, Folder, FolderOpen, FoldVertical, GitFork, Globe, History, KeyRound, Laptop, ListChecks,
  ListTree, Lock, LockOpen, Maximize2, Menu, MessageCircleQuestion, MessageSquare, MessagesSquare, Minimize2, Moon, PanelLeft,
  PanelRight, Pause, Pencil, Play, Plus, RefreshCw, Search, Server, Settings, SquareTerminal, StickyNote, Sun, Target,
  Terminal, Trash2, TriangleAlert, Unplug, WrapText, X,
} from 'lucide-react';
const LUCIDE = {
  sun: Sun, moon: Moon, plus: Plus, search: Search, settings: Settings, terminal: SquareTerminal, laptop: Laptop,
  folder: Folder, folderOpen: FolderOpen, chevronDown: ChevronDown, chevronRight: ChevronRight, chevronUp:
  ChevronUp, caretDown: ChevronDown, caretRight: ChevronRight, check: Check, arrowUp: ArrowUp, arrowUpRight:
  ArrowUpRight, panel: PanelRight, sidebar: PanelLeft, sidebarToggle: PanelLeft, prompt: Terminal, file: StickyNote,
  x: X, alert: TriangleAlert, refresh: RefreshCw, server: Server, key: KeyRound, trash: Trash2, edit: Pencil, globe:
  Globe, more: Ellipsis, archive: Archive, back: ChevronLeft, compact: FoldVertical, copy: Copy, list: ListChecks,
  unplug: Unplug, question: MessageCircleQuestion, arrowDown: ArrowDown, fileText: FileText, fileCode: FileCode,
  fileImage: FileImage, listTree: ListTree, externalLink: ExternalLink, code: Code, fileAny: File, maximize:
  Maximize2, minimize: Minimize2, rewind: History, target: Target, fork: GitFork, fileDiff: FileDiff, terminalPanel:
  SquareTerminal, download: Download, chat: MessageSquare, sideChat: MessagesSquare, requests: CircleDot, wrap: WrapText, braces: Braces, activity: Activity,
  working: CircleEllipsis, clock: Clock, play: Play, pause: Pause, lock: Lock, unlock: LockOpen, eye: Eye, menu: Menu,
};

const GLYPHS = {
  stop: 'M8.5 7.5h7a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1z',
};

export function Icon({ name, size = 16, stroke = 1.75, className, style }) {
  // The sidebar toggle is drawn here: a wide rounded window with a short tick, on an 18-unit grid.
  if (name === 'sidebarToggle') {
    return <svg className={className} style={style} width={size} height={size} viewBox="0 0 18 18" fill="none" stroke="currentColor" strokeWidth={1.3} strokeLinecap="round" aria-hidden="true"><rect x="1.15" y="2.65" width="15.7" height="12.7" rx="3" /><path d="M5.1 6.2v5.6" /></svg>;
  }
  if (name === 'map') {
    return <svg className={className} style={style} width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={stroke} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><rect x="3" y="4" width="7" height="6" rx="1.6" /><rect x="14" y="3" width="7" height="6" rx="1.6" /><rect x="14" y="15" width="7" height="6" rx="1.6" /><path d="M10 7h4" /><path d="M6.5 10v6a2 2 0 0 0 2 2H14" /></svg>;
  }
  if (name === 'share') {
    return <svg className={className} style={style} width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={stroke} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><circle cx="5" cy="12" r="2.5" /><circle cx="19" cy="6" r="2.5" /><circle cx="19" cy="18" r="2.5" /><path d="M7.5 12h4c2 0 2-6 5-6" /><path d="M11.5 12c2 0 2 6 5 6" /></svg>;
  }
  if (GLYPHS[name]) {
    return <svg className={className} style={style} width={size} height={size} viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d={GLYPHS[name]} /></svg>;
  }
  const Component = LUCIDE[name] ?? Ellipsis;
  return <Component className={className} style={style} size={size} strokeWidth={stroke} absoluteStrokeWidth={false} aria-hidden="true" />;
}

// Iris's own mark: the >_ of the app icon in its rainbow, without the tile (the geometry of build/make-icon.py).
// On the welcome screen the underscore blinks, as a prompt's cursor does.
const MARK_STOPS = [[0, '#ff5e57'], [0.2, '#ff9500'], [0.38, '#ffcc00'], [0.56, '#34c759'], [0.76, '#0a84ff'], [1, '#af52de']];
export function IrisMark({ size = 56, className = '' }) {
  return <svg className={`iris-mark ${className}`} width={size} height={size} viewBox="10.25 10 28 28" fill="none" strokeWidth="4.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <defs><linearGradient id="iris-mark-rainbow" gradientUnits="userSpaceOnUse" x1="0" y1="14.3" x2="0" y2="33.7">
      {MARK_STOPS.map(([offset, colour]) => <stop key={offset} offset={offset} stopColor={colour} />)}
    </linearGradient></defs>
    <path d="M14.5 16.5 22 24l-7.5 7.5" stroke="url(#iris-mark-rainbow)" />
    <path className="iris-mark-cursor" d="M25.5 31.5H34" stroke="url(#iris-mark-rainbow)" />
  </svg>;
}
