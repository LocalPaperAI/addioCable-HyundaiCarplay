#!/bin/sh
exec "${ZIG:-zig}" ld.lld "$@"
