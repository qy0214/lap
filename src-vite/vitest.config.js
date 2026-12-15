import { defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'
import svgLoader from 'vite-svg-loader'
import path from 'path'

// Component tests run against the same source tree as the app build, so the
// alias and the SVG-as-component loader have to match vite.config.js.
export default defineConfig({
  plugins: [vue(), svgLoader()],
  resolve: {
    alias: {
      '@': path.resolve(import.meta.dirname, './src'),
    },
  },
  test: {
    environment: 'jsdom',
    include: ['tests/components/**/*.test.js'],
    setupFiles: ['tests/components/setup.js'],
    css: false,
    restoreMocks: true,
  },
})
