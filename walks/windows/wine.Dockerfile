# The image the walk kit runs the Windows app in: the repository's build image (Xvfb, xdotool,
# ImageMagick, ALSA) with 64-bit Wine added. Build it once:
#   docker build -f docker/dev.Dockerfile -t nexus-music-dev docker
#   docker build -f walks/windows/wine.Dockerfile -t nexus-music-w7b-wine:local walks/windows
FROM nexus-music-dev
RUN apt-get update && apt-get install -y --no-install-recommends wine64 xauth \
    && rm -rf /var/lib/apt/lists/*
