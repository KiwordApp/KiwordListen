// Compare visible pixels with the picker surfaces (#18181b and near-white).
// Ignore transparent padding so small glyphs are judged by their artwork.
export function iconBacking(
  pixels: Uint8ClampedArray,
): "light" | "dark" | undefined {
  let weight = 0;
  let weakOnDark = 0;
  let weakOnLight = 0;
  const linear = (v: number) => {
    const s = v / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  for (let i = 0; i < pixels.length; i += 4) {
    const alpha = pixels[i + 3] / 255;
    if (alpha < 0.15) continue;
    const luminance =
      0.2126 * linear(pixels[i]) +
      0.7152 * linear(pixels[i + 1]) +
      0.0722 * linear(pixels[i + 2]);
    weight += alpha;
    if ((luminance + 0.05) / 0.06 < 3) weakOnDark += alpha;
    if (1.05 / (luminance + 0.05) < 3) weakOnLight += alpha;
  }
  if (weakOnDark > weight * 0.7) return "light";
  if (weakOnLight > weight * 0.7) return "dark";
}
