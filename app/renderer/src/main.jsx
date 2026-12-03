import './web-bridge.js';
import { createRoot } from 'react-dom/client';
import { App } from './App.jsx';
import './styles.css';
import './workspace.css';
import './app.css';
import { getState, setAppearance } from './store.js';
import { watchSystemAppearance } from './appearance.js';

setAppearance(getState().appearance, { persist: false });
watchSystemAppearance(theme => setAppearance(theme, { persist: false }));
createRoot(document.getElementById('root')).render(<App />);
