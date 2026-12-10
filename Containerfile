# The site: nginx with the generated output baked in. This image is rebuilt
# on every refresh that changes the output, by deploy/refresh.sh, which runs
# the generator first so that out/public exists.
#
#   docker build -t phillydata-site .

# Pinned by digest so a refresh never picks up a new base image by surprise.
# To update: docker pull nginx:stable-alpine, then copy the digest it prints.
FROM docker.io/library/nginx:stable-alpine@sha256:8eb04fe3b385090e9aa02961f77398ad09b6bf33ab07f6669a5bb7acce22c0d3
COPY deploy/nginx.conf /etc/nginx/conf.d/default.conf
COPY out/public/ /usr/share/nginx/html/
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD wget -q -O /dev/null http://127.0.0.1/status.json || exit 1
