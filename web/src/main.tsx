import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { takeToken } from './api/token';
import { listenForRetry } from './stores/transfers';
import './index.css';

takeToken();
listenForRetry();
const root = document.getElementById('root');
if (root) createRoot(root).render(<StrictMode><App /></StrictMode>);
