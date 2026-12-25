# AWS Emulator for the connection test: AWS publishes a Linux package and no image, so this installs one release of
# it, checked against the digests of the packages whose signatures were verified when it was pinned.
FROM public.ecr.aws/amazonlinux/amazonlinux:2023-minimal@sha256:115cd96018a95d1e173735e9f947986b0fe2bd6015e4e3f6e9dea9130f303c65
ARG VERSION=1.0.1384
ARG SHA256_aarch64=8a851ec5171b55624457d5d00358cd67d41f1167fa2b152fca28cf87884bfd5c
ARG SHA256_x86_64=134bb3ea1c3b0ba583b8c2f62f61365d93b2b8d147822d221593a70526346bae
RUN arch="$(uname -m)" \
  && case "$arch" in aarch64) digest="$SHA256_aarch64" ;; x86_64) digest="$SHA256_x86_64" ;; *) exit 1 ;; esac \
  && curl -fsSL -o /tmp/aws-emulator.rpm \
    "https://downloads.aws.com/aws-emulator/packages/aws-emulator/LTS/aws-emulator-$VERSION-1-$arch.rpm" \
  && echo "$digest  /tmp/aws-emulator.rpm" | sha256sum -c - \
  && rpm -i /tmp/aws-emulator.rpm \
  && rm /tmp/aws-emulator.rpm \
  && mkdir -p /home/emulator \
  && chown 1000 /home/emulator
USER 1000
# Docker forwards the published ports, on the host's loopback only, to this address inside the container.
ENV HOME=/home/emulator EMULATOR_BIND_ADDRESS=0.0.0.0
ENTRYPOINT ["aws-emulator"]
