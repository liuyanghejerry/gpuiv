import { mkdtempSync, readFileSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { defineComponent, ref } from "vue"
import { describe, expect, it } from "vitest"
import { connectTest } from "../automation/client.js"
import { toGpuixStyle } from "../reconciler/vue-renderer.js"
import type { TransformStyle } from "../types.js"
import { createTestApp, hasNativeTestRenderer } from "../testing.js"
import { readPng } from "./png-readback.js"

const describeNative = hasNativeTestRenderer ? describe : describe.skip

describe("transform style wire shape", () => {
  it("passes transform through toGpuixStyle and merges arrays", () => {
    const single = toGpuixStyle({ opacity: 0.5, transform: { translateX: 10, scaleY: 2 } })
    expect(single).toEqual({ opacity: 0.5, transform: { translateX: 10, scaleY: 2 } })

    const merged = toGpuixStyle([
      { transform: { translateX: 10 } },
      { transform: { scaleX: 1.5 } },
    ])
    expect(merged.transform).toEqual({ scaleX: 1.5 })

    const hover = toGpuixStyle({ hover: { transform: { scaleX: 1.1, scaleY: 1.1 } } })
    expect(hover).toEqual({ hover: { transform: { scaleX: 1.1, scaleY: 1.1 } } })
  })
})

describeNative("ElementTransform style (GPU)", () => {
  it("moves paint, recorded bounds, and hit-testing together while layout stays put", async () => {
    const transform = ref<TransformStyle | undefined>(undefined)
    const clicks: string[] = []
    const layouts: Array<{ x?: number; y?: number; width?: number; height?: number }> = []

    const app = createTestApp(
      defineComponent({
        setup: () => () => (
          <div style={{ width: "100%", height: "100%", backgroundColor: "#ffffff", position: "relative" }}>
            <div
              testId="box"
              style={{
                position: "absolute",
                left: 30,
                top: 40,
                width: 50,
                height: 40,
                backgroundColor: "#ff0000",
                transform: transform.value,
              }}
              onClick={() => clicks.push("box")}
              onLayout={(event) => layouts.push({ x: event.x, y: event.y, width: event.width, height: event.height })}
            />
            <div
              testId="sibling"
              style={{
                position: "absolute",
                left: 30,
                top: 100,
                width: 50,
                height: 20,
                backgroundColor: "#00ff00",
              }}
            />
          </div>
        ),
      }),
      { width: 400, height: 300 }
    )

    const folder = mkdtempSync(join(tmpdir(), "gpuiv-transform-"))
    const file = join(folder, "paint.png")
    try {
      await app.settle()
      const id = app.renderer.findByTestId("box")!.id
      const siblingId = app.renderer.findByTestId("sibling")!.id
      const before = app.renderer.getElementBounds(id)!
      const siblingBefore = app.renderer.getElementBounds(siblingId)!
      expect(before.width).toBeCloseTo(50, 3)
      expect(before.height).toBeCloseTo(40, 3)

      transform.value = {
        translateX: 180,
        translateY: 60,
        scaleX: 2,
        scaleY: 2,
        originX: 0,
        originY: 0,
      }
      await app.settle()
      await app.settle()

      const after = app.renderer.getElementBounds(id)!
      // Layout origin stays (30, 40); box translates by (180, 60) and scales 2x.
      expect(after.x).toBeCloseTo(before.x + 180, 3)
      expect(after.y).toBeCloseTo(before.y + 60, 3)
      expect(after.width).toBeCloseTo(100, 3)
      expect(after.height).toBeCloseTo(80, 3)
      expect(app.renderer.getElementBounds(siblingId)).toEqual(siblingBefore)

      // onLayout keeps reporting the layout box, not the scaled paint box.
      const lastLayout = layouts.at(-1)!
      expect(lastLayout.width).toBeCloseTo(50, 3)
      expect(lastLayout.height).toBeCloseTo(40, 3)

      app.renderer.captureScreenshot(file)
      const image = readPng(readFileSync(file))
      const viewport = app.renderer.getWindowSize()
      const scaleX = image.width / viewport.width
      const scaleY = image.height / viewport.height
      const pixel = (x: number, y: number) =>
        image.pixel(Math.floor((x + 0.5) * scaleX), Math.floor((y + 0.5) * scaleY))

      const oldCx = before.x + before.width / 2
      const oldCy = before.y + before.height / 2
      const newCx = after.x + after.width / 2
      const newCy = after.y + after.height / 2
      expect(pixel(newCx, newCy)[0]).toBeGreaterThan(230)
      expect(pixel(newCx, newCy)[1]).toBeLessThan(40)
      expect(pixel(oldCx, oldCy)[0]).toBeGreaterThan(230)
      expect(pixel(oldCx, oldCy)[1]).toBeGreaterThan(230)

      // Old layout center misses the transformed hitbox; painted center hits it.
      app.renderer.nativeSimulateClick(oldCx, oldCy)
      await app.settle()
      expect(clicks).toEqual([])
      app.renderer.nativeSimulateClick(newCx, newCy)
      await app.settle()
      expect(clicks).toEqual(["box"])

      // Automation clicks through reported bounds and also lands on the box.
      const automation = await connectTest(app.renderer, app.settle)
      await automation.getByTestId("box").click()
      expect(clicks).toEqual(["box", "box"])
    } finally {
      app.unmount()
      rmSync(folder, { recursive: true, force: true })
    }
  })

  it("composes nested parent and child transforms in painted bounds and clicks", async () => {
    const active = ref(false)
    let clicks = 0
    const app = createTestApp(
      defineComponent({
        setup: () => () => (
          <div style={{ width: "100%", height: "100%" }}>
            <div
              testId="outer"
              style={{
                position: "relative",
                marginLeft: 40,
                marginTop: 30,
                width: 100,
                height: 100,
                transform: active.value
                  ? { scaleX: 2, scaleY: 2, originX: 0, originY: 0, translateX: 20, translateY: 10 }
                  : undefined,
              }}
            >
              <div
                testId="inner"
                style={{
                  position: "absolute",
                  left: 10,
                  top: 10,
                  width: 20,
                  height: 20,
                  backgroundColor: "#0000ff",
                  transform: active.value ? { translateX: 15, translateY: 5 } : undefined,
                }}
                onClick={() => clicks++}
              />
            </div>
          </div>
        ),
      }),
      { width: 400, height: 300 }
    )
    try {
      await app.settle()
      const outerId = app.renderer.findByTestId("outer")!.id
      const id = app.renderer.findByTestId("inner")!.id
      const outerBefore = app.renderer.getElementBounds(outerId)!
      const before = app.renderer.getElementBounds(id)!

      active.value = true
      await app.settle()
      await app.settle()

      const bounds = app.renderer.getElementBounds(id)!
      // Self translate moves child layout box by (15, 5). Parent matrix has
      // origin at its own layout origin (outerBefore.x, outerBefore.y), scale 2
      // and translate (20, 10), applied after the child's transform.
      const ox = outerBefore.x + (before.x + 15 - outerBefore.x) * 2 + 20
      const oy = outerBefore.y + (before.y + 5 - outerBefore.y) * 2 + 10
      expect(bounds.x).toBeCloseTo(ox, 3)
      expect(bounds.y).toBeCloseTo(oy, 3)
      expect(bounds.width).toBeCloseTo(before.width * 2, 3)
      expect(bounds.height).toBeCloseTo(before.height * 2, 3)

      const automation = await connectTest(app.renderer, app.settle)
      await automation.getByTestId("inner").click()
      expect(clicks).toBe(1)
    } finally {
      app.unmount()
    }
  })
})
