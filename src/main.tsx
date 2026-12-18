import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { MotionProvider } from './motion'
import './index.css'
import App from './App.tsx'

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <MotionProvider>
      <App />
    </MotionProvider>
  </StrictMode>,
)
