#!/bin/bash
# Stands in for the browser: lists its descriptors in the workspace and answers the start of its input.
ls /proc/$$/fd > browser.fd
head -c 5 <&3 >&4
