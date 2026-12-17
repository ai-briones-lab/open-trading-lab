import React from 'react'
import ReactDOM from 'react-dom/client'
import { HashRouter } from 'react-router-dom'
import App from './App'
import { LiveProvider, ThemeProvider } from './hooks'
import './styles.css'

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <ThemeProvider>
      <LiveProvider>
        <HashRouter>
          <App />
        </HashRouter>
      </LiveProvider>
    </ThemeProvider>
  </React.StrictMode>,
)
