# The local S3-compatible object store: the Versity S3 Gateway over a directory. The release image runs as root
# and has no data directory, so this adds one that a non-root user owns; a new volume starts as a copy of it.
FROM ghcr.io/versity/versitygw:v1.12.0@sha256:6c597c8e9f7aa4ea25ebc1c414349949d1b385a08eac84705e1ec2a876bb8158
RUN mkdir -p /data/buckets /data/versions && chown -R 1000:1000 /data
USER 1000:1000
EXPOSE 9000
