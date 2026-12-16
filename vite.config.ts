import { resolve } from 'path'
import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import Components from 'unplugin-vue-components/vite'
import { AntDesignVueResolver } from 'unplugin-vue-components/resolvers'
import dayjs from 'dayjs'

const buildStamp = dayjs().format('YYYYMMDDHHmmss')
const buildTime = dayjs().format('YYYY-MM-DD HH:mm:ss')

export default defineConfig({
  root: resolve(__dirname, 'src/renderer'),
  resolve: {
    alias: {
      '@': resolve(__dirname, 'src/renderer/src'),
      '@shared': resolve(__dirname, 'src/shared')
    }
  },
  plugins: [
    vue(),
    Components({
      dts: false,
      resolvers: [AntDesignVueResolver({ importStyle: false })]
    }),
    {
      name: 'inject-build-time',
      transformIndexHtml(html: string) {
        return html.replace('<%- buildTime %>', buildTime)
      }
    }
  ],
  base: './',
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true
  },
  build: {
    outDir: resolve(__dirname, 'dist'),
    emptyOutDir: true,
    rollupOptions: {
      input: {
        main: resolve(__dirname, 'src/renderer/index.html'),
        'portal-bar': resolve(__dirname, 'src/renderer/portal-bar.html')
      },
      treeshake: true,
      onwarn(warning, warn) {
        if (warning.code === 'EMPTY_BUNDLE') return
        warn(warning)
      },
      output: {
        entryFileNames: `assets/[name]-[hash]-${buildStamp}.js`,
        chunkFileNames: `assets/[name]-[hash]-${buildStamp}.js`,
        assetFileNames: `assets/[name]-[hash]-${buildStamp}.[ext]`,
        manualChunks(id) {
          if (id.includes('node_modules')) {
            const match = id.match(/node_modules\/(.+?)(\/|$)/)
            if (match) {
              const packageName = match[1].replace('@', '').replace('/', '-')
              return `vendor-${packageName}`
            }
          }
          return undefined
        }
      },
      plugins: [
        {
          name: 'remove-empty-chunks',
          generateBundle(_options, bundle): void {
            for (const [key, chunk] of Object.entries(bundle)) {
              if (chunk.type === 'chunk' && chunk.code.trim() === '') {
                delete bundle[key]
              }
            }
          }
        }
      ]
    },
    minify: 'terser',
    terserOptions: {
      compress: {
        drop_console: ['log', 'debug', 'trace'],
        drop_debugger: true
      }
    },
    chunkSizeWarningLimit: 1400
  }
})
