import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  plugins: [react()],
  build: {
    rollupOptions: {
      output: {
        manualChunks: {
          xyflow: ['@xyflow/react'],
          echarts: ['echarts'],
          codemirror: [
            '@codemirror/merge',
            '@codemirror/state',
            '@codemirror/view',
            '@codemirror/lang-markdown',
          ],
          icons: ['lucide-react'],
        },
      },
    },
  },
  server: {
    port: 5175,
    proxy: {
      '/api': 'http://127.0.0.1:8088',
      '/openapi.json': 'http://127.0.0.1:8088',
      '/ws': {
        target: 'ws://127.0.0.1:8088',
        ws: true,
      },
    },
  },
});
