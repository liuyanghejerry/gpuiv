import { defineComponent } from "vue"
import { describe, expect, it } from "vitest"
import type { NativeRenderer } from "../types.js"
import { createTestApp, hasNativeTestRenderer } from "../testing.js"

const describeNative = hasNativeTestRenderer ? describe : describe.skip

describeNative("Dock badge", () => {
  it("records set and cleared labels on the test renderer", async () => {
    const app = createTestApp(
      defineComponent({ setup: () => () => <text>Window</text> }),
      { width: 320, height: 200 }
    )
    try {
      await app.settle()
      expect(app.renderer.getDockBadge()).toBeNull()
      app.renderer.setDockBadge("12")
      await app.settle()
      expect(app.renderer.getDockBadge()).toBe("12")

      const nativeSurface: NativeRenderer = app.renderer
      nativeSurface.setDockBadge?.("3")
      expect(app.renderer.getDockBadge()).toBe("3")

      app.renderer.setDockBadge(null)
      expect(app.renderer.getDockBadge()).toBeNull()
      app.renderer.setDockBadge("4")
      app.renderer.setDockBadge(null)
      expect(app.renderer.getDockBadge()).toBeNull()
    } finally {
      app.unmount()
    }
  })
})
