<script lang="ts">
  let { values = [], height = 30, second = null, fill = true }: { values: number[]; height?: number; second?: number[] | null; fill?: boolean } = $props();

  function path(v: number[], w: number, h: number, max: number) {
    if (v.length < 2) return { l: '', a: '' };
    const step = w / (v.length - 1);
    const pts = v.map((x, i) => [i * step, h - 3 - (Math.max(0, x) / max) * (h - 6)]);
    const l = 'M' + pts.map((p) => `${p[0].toFixed(1)} ${p[1].toFixed(1)}`).join(' L');
    return { l, a: `${l} L${w} ${h} L0 ${h} Z` };
  }

  const W = 200;
  let max = $derived(Math.max(1e-9, ...values, ...(second ?? [])) * 1.12);
  let p = $derived(path(values, W, height, max));
  let p2 = $derived(second ? path(second, W, height, max) : null);
</script>

<svg class="spark" viewBox="0 0 {W} {height}" preserveAspectRatio="none" style="height:{height}px">
  {#if fill}<path class="a" d={p.a} />{/if}
  <path class="l" d={p.l} vector-effect="non-scaling-stroke" />
  {#if p2}<path class="l2" d={p2.l} vector-effect="non-scaling-stroke" />{/if}
</svg>

<style>
  .spark { width: 100%; display: block; }
  .a { fill: var(--soft); }
  .l { fill: none; stroke: var(--accent); stroke-width: 1.7; }
  .l2 { fill: none; stroke: var(--info); stroke-width: 1.5; stroke-dasharray: 4 3; }
</style>
