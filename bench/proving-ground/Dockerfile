# The load generator: Node's standard library only, nothing installed.
# The digest is the multi-platform index (amd64, arm64), so the same line
# works on Linux and on Docker Desktop for Windows.
FROM node:22.23.5-alpine3.24@sha256:1314fb30ec37592d5845e5a160d522c0e680972aa534549940b8d73bde88481a
COPY generator/ /generator/
USER node
ENTRYPOINT ["node", "/generator/main.mjs"]
