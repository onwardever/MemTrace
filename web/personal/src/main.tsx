import React from 'react';
import { createRoot } from 'react-dom/client';
import './index.css';
import { App } from './App';
import { extractTicketFromHash, stripTicketFromBrowserLocation } from './pairing';

// Read pairing ticket from URL fragment immediately, then erase fragment from address bar & history.
const initialTicket = extractTicketFromHash(window.location.hash);
stripTicketFromBrowserLocation();

createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App initialTicket={initialTicket} />
  </React.StrictMode>,
);
