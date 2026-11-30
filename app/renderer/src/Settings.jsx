import { Icon } from './Icons.jsx';
import { ModelsPage } from './ModelSettings.jsx';
import { HostsPage } from './Hosts.jsx';
import { UsagePage } from './UsageSettings.jsx';
import { openSettings, useStore } from './store.js';

export const SETTINGS_PAGES = [
  { id: 'providers', label: 'Models', icon: 'prompt', title: 'Models', Page: ModelsPage },
  { id: 'hosts', label: 'SSH hosts', icon: 'laptop', title: 'SSH hosts', Page: HostsPage },
  { id: 'usage', label: 'Usage', icon: 'activity', title: 'Usage', Page: UsagePage },
];

export function SettingsPage() {
  const tab = useStore(s => s.settingsTab);
  const page = SETTINGS_PAGES.find(p => p.id === tab) ?? SETTINGS_PAGES.find(p => p.id === 'providers');
  return (
    <div className="settings-backdrop" onMouseDown={e => { if (e.target === e.currentTarget) openSettings(false); }}>
      <div className="settings-page-root" role="dialog" aria-modal="true" aria-label="Settings">
        <header className="settings-head">
          <span className="settings-head-title">Settings</span>
          <button className="tool-button" onClick={() => openSettings(false)} aria-label="Back to app" title="Close (Esc)"><Icon name="x" size={18} stroke={1.6} /></button>
        </header>
        <div className="settings-body">
          <aside className="settings-sidebar">
            <nav className="settings-sidebar-nav">
              {SETTINGS_PAGES.map(p => <button key={p.id} className={`nav-item ${p.id === page.id ? 'active' : ''}`} onClick={() => openSettings(true, p.id)}><Icon name={p.icon} size={18} stroke={1.6} /> {p.label}</button>)}
            </nav>
          </aside>
          <main className="settings-main">
            <div className="settings-content">
              <h1 className="settings-title">{page.title}</h1>
              <page.Page />
            </div>
          </main>
        </div>
      </div>
    </div>
  );
}
