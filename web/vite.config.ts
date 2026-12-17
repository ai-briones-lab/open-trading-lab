import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

export default defineConfig({
  plugins: [react()],
  base: './',
  build: {
    outDir: 'dist',
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (id.includes('node_modules/@codemirror') || id.includes('node_modules/@lezer') || id.includes('node_modules/codemirror')) return 'codemirror'
          if (id.includes('node_modules/lightweight-charts') || id.includes('node_modules/fancy-canvas')) return 'charts'
          if (id.includes('node_modules/marked') || id.includes('node_modules/dompurify')) return 'markdown'
          if (id.includes('node_modules/react') || id.includes('node_modules/scheduler')) return 'react'
        },
      },
    },
  },
  server: {
    host: '127.0.0.1',
    port: 5188,
    strictPort: true,
    allowedHosts: ['10.8.0.1', 'localhost'],
    proxy: { '/api': 'http://127.0.0.1:8000' },
  },
})
