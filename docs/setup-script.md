# Your own tools in every sandbox

Every sandbox starts as a copy of one base image, whose tools dine pins. To add your own (say `sqlite3`, `pixi` or a CLI of yours), give the machine a setup script:

```sh
dine machine set --setup-script setup.sh   # `-` reads standard input
dine machine show                           # the image in use, and how its last build went
dine machine set --setup-script none        # back to the plain base
```

dine restores the base into a VM of its own, runs the script there as root (with no `#!` line it runs in `sh`), and keeps that VM's disk as this machine's image. The command waits for the build. New sandboxes start from the image once it is built; sandboxes made before keep their disks.

- **When it builds.** When you set a script, and when `dined` starts and the image the script makes is missing: an update that changes the base recipe names a new image, so it is built again on the new base. Each image is named after the base and the script (`dine-own-<hash>:image`). Until it is built, and if that build fails, new sandboxes start from the image built on the older base; `dine machine show` says so.
- **When it fails.** `dine machine set` prints the end of what the script printed (control characters removed) and exits with an error, `dine machine show` keeps showing it, and the owners are told. New sandboxes keep starting from the last image that built, or from the plain base when none has. A script still running after an hour fails.
- **Who gets it.** Sandboxes made on this machine's microVMs. A bare sandbox (`dine new --bare`) starts from the plain base: it gets nothing of yours but what was granted to it. gVisor machines (no KVM) and Sprites do not take a setup script.
- **Who may set it.** The owner at the machine only (`dine machine set` on the machine itself): it runs as root in every new sandbox's image, so no device, the LAN app or a person signed in to the app may set or read it, and `--on` refuses it.
- **What it can reach.** The public internet, with a new sandbox's rules: not the host, your network, the cloud's metadata services or the machine's own addresses. It gets no credential and no folder of yours. Its traffic is not in the network audit log, and its VM (2 GB of memory while it runs) is not counted against the memory sandboxes may hold. Put no secret in it: whatever it leaves is in every new sandbox (the script itself is overwritten and deleted from the image when it ends).
- **Room.** The image keeps the base's disk (8 GiB, about 3 GB of it free), and a new sandbox grows it to its own size. Each image takes about as much host disk as the base (about 5 GB); dine deletes an image once no new sandbox starts from it.
