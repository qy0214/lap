// Asset imports. Vite resolves these through `vite-svg-loader` (SVG files become
// components) or as URLs, but TypeScript needs the shapes spelled out before it
// can check the JavaScript that imports them.

declare module '*.svg' {
  import type { DefineComponent } from 'vue'
  const component: DefineComponent<Record<string, unknown>, Record<string, unknown>, unknown>
  export default component
}

declare module '*.svg?raw' {
  const content: string
  export default content
}

declare module '*.svg?url' {
  const src: string
  export default src
}

declare module '*.jpg' {
  const src: string
  export default src
}

declare module '*.jpeg' {
  const src: string
  export default src
}

declare module '*.webp' {
  const src: string
  export default src
}

declare module '*.gif' {
  const src: string
  export default src
}

declare module '*.avif' {
  const src: string
  export default src
}

declare module '*.woff2' {
  const src: string
  export default src
}

declare module '*.css' {
  const content: string
  export default content
}

// `import.meta.glob` comes from Vite. The tree does not reference
// `vite/client` (it would redeclare the asset modules above), so only the one
// member the code actually uses is declared here.
interface ImportMeta {
  glob: (
    pattern: string | string[],
    options?: { eager?: boolean; import?: string; query?: string | Record<string, string> },
    // Callers index the result and call what they find, so `any` is the honest
    // shape for a Vite glob whose module list depends on the filesystem.
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
  ) => Record<string, any>
  // Injected by Vite at build time; the tree only reads DEV.
  readonly env: { readonly DEV: boolean; readonly PROD: boolean; readonly MODE: string }
}
