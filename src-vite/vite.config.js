import { defineConfig } from 'vite'
import vueDevTools from 'vite-plugin-vue-devtools'
import vue from '@vitejs/plugin-vue'
import tailwindcss from "@tailwindcss/vite";
import svgLoader from 'vite-svg-loader'
import { fileURLToPath } from 'url'

// https://vitejs.dev/config/
export default defineConfig(({ mode }) => ({
  plugins: [
    vue(),
    mode === 'development' && vueDevTools(),
    tailwindcss(),
    svgLoader()
  ],
  server: {
    port: 3580
  },
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
    },
  },
  // The sources keep their console.log calls for `tauri dev`; `pure` lets the
  // production build drop them instead of shipping 61 debug lines to the webview.
  esbuild: {
    pure: ['console.log', 'console.debug'],
  },
  build: {
    outDir: './dist',
    emptyOutDir: true,
    sourcemap: false,
  }
}));
