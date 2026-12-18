import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import path from 'path';

export default defineConfig({
  plugins: [react()],
  base: './', // Rutas relativas: el bundle se sirve desde el protocolo de la app (Tauri)
  publicDir: 'public', // Asegura que los assets de la carpeta public se copien directamente a dist
  build: {
    outDir: 'dist',
    assetsDir: 'assets',
    emptyOutDir: true,
    target: 'es2022',
    chunkSizeWarningLimit: 700,
    rollupOptions: {
      output: {
        // Librerías estables en su propio archivo: se cachean aparte y el
        // código de la app (lo que cambia) pesa menos.
        manualChunks: {
          react: ['react', 'react-dom', 'react-router-dom'],
          motion: ['framer-motion'],
        },
      },
    },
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