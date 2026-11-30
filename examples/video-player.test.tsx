import { defineComponent } from 'vue'
import { describe, expect, it, vi } from 'vitest'
import { mountHeadless } from '../packages/vue/src/__tests__/headless.js'
import { VideoPlayerApp, type PlayerState, type VideoPlayer } from './video-player'

function fakePlayer(initial: Partial<PlayerState> = {}) {
  let state: PlayerState = {
    status: 'ready',
    playing: false,
    muted: false,
    hasAudio: true,
    currentTime: 65,
    duration: 120,
    title: 'clip.mp4',
    details: '1280×720 · H264 · 30 fps · AAC 48 kHz',
    error: null,
    ...initial,
  }
  const listeners = new Set<() => void>()
  const spies = {
    attach: vi.fn(),
    dispose: vi.fn(),
    togglePlay: vi.fn(),
    toggleMute: vi.fn(),
    play: vi.fn(),
    pause: vi.fn(),
    seek: vi.fn(),
    skip: vi.fn(),
  }
  const player = {
    ...spies,
    subscribe(listener: () => void) {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    getSnapshot: () => state,
  } as unknown as VideoPlayer

  return {
    player,
    spies,
    set(patch: Partial<PlayerState>) {
      state = { ...state, ...patch }
      for (const listener of listeners) listener()
    },
  }
}

function mount(fake: ReturnType<typeof fakePlayer>) {
  const App = defineComponent({
    setup() {
      return () => <VideoPlayerApp player={fake.player} />
    },
  })
  return mountHeadless(App)
}

function testId(app: ReturnType<typeof mountHeadless>, value: string): number {
  const op = app.renderer.opsOf('setCustomProp').find((entry) => entry[2] === 'testId' && entry[3] === value)
  if (!op) throw new Error(`Missing testId: ${value}`)
  return op[1] as number
}

function hasTestId(app: ReturnType<typeof mountHeadless>, value: string): boolean {
  return app.renderer.opsOf('setCustomProp').some((entry) => entry[2] === 'testId' && entry[3] === value)
}

function click(app: ReturnType<typeof mountHeadless>, value: string): void {
  app.dispatch({ elementId: testId(app, value), eventType: 'click', clickCount: 1 })
}

describe('video player example', () => {
  it('routes transport controls and disposes the player with the view', async () => {
    const fake = fakePlayer()
    const app = mount(fake)
    try {
      await app.settle()
      expect(app.renderer.allTexts()).toContain('1:05 / 2:00')
      expect(app.renderer.allTexts()).toContain('clip.mp4')
      expect(fake.spies.attach).toHaveBeenCalledWith(expect.objectContaining({ type: 'img' }))

      click(app, 'play-pause')
      click(app, 'skip-back')
      click(app, 'skip-forward')
      click(app, 'mute')

      expect(fake.spies.togglePlay).toHaveBeenCalledTimes(1)
      expect(fake.spies.skip.mock.calls).toEqual([[-5], [5]])
      expect(fake.spies.toggleMute).toHaveBeenCalledTimes(1)
    } finally {
      app.unmount()
    }
    expect(fake.spies.dispose).toHaveBeenCalledTimes(1)
  })

  it('seeks from the bar and resumes a previously playing run', async () => {
    const fake = fakePlayer({ playing: true })
    const app = mount(fake)
    try {
      await app.settle()
      const id = testId(app, 'seek-bar')
      app.renderer.elementBounds.set(id, { x: 100, y: 0, width: 200, height: 24 })
      app.dispatch({ elementId: id, eventType: 'mouseDown', button: 0, x: 200, y: 12 })
      app.dispatch({ elementId: id, eventType: 'mouseUp', button: 0, x: 200, y: 12 })

      expect(fake.spies.pause).toHaveBeenCalledTimes(1)
      expect(fake.spies.seek).toHaveBeenCalledTimes(1)
      expect(fake.spies.seek.mock.calls[0]![0]).toBeCloseTo(60, 0)
      expect(fake.spies.play).toHaveBeenCalledTimes(1)
    } finally {
      app.unmount()
    }
  })

  it('renders external-state updates and media errors', async () => {
    const fake = fakePlayer({
      status: 'loading',
      hasAudio: false,
      currentTime: 0,
      duration: 0,
      details: 'Opening…',
    })
    const app = mount(fake)
    try {
      await app.settle()
      expect(app.renderer.allTexts()).toContain('Loading video…')
      expect(hasTestId(app, 'mute')).toBe(false)

      fake.set({ status: 'error', error: 'Unsupported codec', details: 'Unsupported codec' })
      await app.settle()
      expect(app.renderer.allTexts()).toContain('Unsupported codec')
    } finally {
      app.unmount()
    }
  })
})
