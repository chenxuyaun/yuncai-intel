import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { installAuthFetchInterceptor } from './utils/apiAuth';
import App from './App';
import './styles.css';

installAuthFetchInterceptor();

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
