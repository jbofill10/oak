import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { DiffWorkers } from './components/Diff';
import './styles.css';

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <DiffWorkers>
      <App />
    </DiffWorkers>
  </StrictMode>,
);
