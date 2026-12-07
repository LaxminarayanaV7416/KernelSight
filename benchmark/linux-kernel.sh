#!/bin/sh

./scripts/config --enable CONFIG_BPF
./scripts/config --enable CONFIG_BPF_SYSCALL
./scripts/config --enable CONFIG_BPF_JIT
./scripts/config --enable CONFIG_HAVE_EBPF_JIT
./scripts/config --enable CONFIG_BPF_EVENTS
./scripts/config --enable CONFIG_DEBUG_INFO_BTF
./scripts/config --enable CONFIG_TASKSTATS
./scripts/config --enable CONFIG_TASK_DELAY_ACCT
./scripts/config --enable CONFIG_TASK_XACCT
./scripts/config --enable CONFIG_TASK_IO_ACCOUNTING

make defconfig
make -j$(nproc) bzImage modules

mkdir -p ./build/output/modules \
    && make INSTALL_MOD_PATH=./build/output/modules modules_install \
    && cp arch/x86/boot/bzImage ./build/output/bzImage \
    && cp .config ./build/output/kernel.config
