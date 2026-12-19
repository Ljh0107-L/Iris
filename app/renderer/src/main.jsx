import { createRoot } from 'react-dom/client';
import { App } from './App.jsx';
import './styles/styles.css';
import './styles/workspace.css';
import './styles/app.css';
import { getState, setAppearance } from './store.js';
import { watchSystemAppearance } from './appearance.js';

setAppearance(getState().appearance, { persist: false });
watchSystemAppearance(theme => setAppearance(theme, { persist: false }));
createRoot(document.getElementById('root')).render(<App />);
