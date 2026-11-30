# GPUIV 官网

[简体中文](https://liuyanghejerry.github.io/gpuiv/) · [English](https://liuyanghejerry.github.io/gpuiv/en/) · [框架仓库](https://github.com/liuyanghejerry/gpuiv/tree/main)

GitHub Pages 从 `gh-pages` 分支根目录构建并发布官网。修改 `_layouts/home.html` 更新两个语言版本的布局，修改 `_data/zh.yml` 和 `_data/en.yml` 更新文案。`_data/demos.yml` 记录示例源码位置和截图尺寸。

在这个分支安装 GitHub Pages 所用的 Jekyll 3.10，然后从分支根目录预览。

```sh
gem install jekyll -v 3.10.0
jekyll serve
```

本地地址为 `http://localhost:4000/gpuiv/`。推送至 `gh-pages` 后，可在仓库的 Actions 页查看 Pages 部署结果。

## 素材

- 示例图片来自框架主分支的 [docs/images](https://github.com/liuyanghejerry/gpuiv/tree/main/docs/images)，以 WebP 提供。更新示例时，请从相应的原始应用截图导出。
- 首页的渲染分层插图使用内置 ImageGen 生成。两种分辨率位于 `assets/render-stack.webp` 和 `assets/render-stack-small.webp`。
- 字体使用 Geist 和 Font Awesome 4 图标子集。字体授权随文件提供。[Geist 授权](assets/fonts/OFL.txt) · [Font Awesome 授权](assets/fonts/Font-Awesome-LICENSE.txt)

<details>
<summary>首页插图生成提示词</summary>

Isometric exploded V-shaped rendering stack in machined graphite and translucent jade glass, on a near-black background. For a Vue desktop renderer website, make one precise, tactile 3D industrial product illustration, landscape 5:4. A large, recognizable wide angular V chevron lying horizontally in perspective, its point facing toward the viewer: the top piece is a thick translucent chartreuse glass V, acid-lime edge and golden-green highlights, etched fine parallel wafer traces under its polished surface. Two matching separated V-shaped layers below it, one emerald optical glass and one dark graphite with tiny machined contact pins. The silhouette of every slab is a V with an open notch, not square chips. A subtly visible technical floor grid, fine matte surface, soft grounding shadow, almost black background (#101411) fading empty at all edges. Refined macro lens, crisp facet edges, restrained studio lighting, bold object filling most of frame with breathing room at edges. Centered complete object. No typography, logos, labels, numbers, UI, annotations, people, smoke or flares.

</details>
