/** @type {import('next').NextConfig} */
const nextConfig = {
  // Electron dosyayı file:// ile yüklediği için statik dışa aktarma gerekli.
  // Next 14'te `next export` komutu kaldırıldı; çıktı `next build` sırasında `out/` altına yazılır.
  output: 'export',
  trailingSlash: true,
  images: {
    unoptimized: true,
  },
};

module.exports = nextConfig;
