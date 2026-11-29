import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import path from 'path';

export default defineConfig({
  plugins: [react()],
  base: './', // OBLIGATORIO: Genera rutas relativas para el protocolo file:// de Electron
  publicDir: 'public', // Asegura que los assets de la carpeta public se copien directamente a dist
  build: {
    outDir: 'dist',
    assetsDir: 'assets',
    emptyOutDir: true,
  },
  server: {
    port: 5173,
    strictPort: true,
    // En Windows, vigilar src-tauri/ (carpeta target/ de Rust) hace que Vite
    // falle con EBUSY mientras cargo compila.
    watch: { ignored: ['**/src-tauri/**'] },
  },
  resolve: {
    alias: {
      '@': path.resolve(__dirname, './src'),
    },
  },
});