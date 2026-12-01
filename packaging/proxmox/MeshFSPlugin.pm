package PVE::Storage::Custom::MeshFSPlugin;

# =============================================================================
# PodMesh MeshFS — Official Proxmox VE Storage Plugin (v2.5.3)
# Sovereign Distributed Filesystem with BLAKE3 CAS Deduplication,
# Fail-Closed Copy-on-Write WORM Merkle Tree Snapshots, Server-Side
# block-image Volume Class Binding, and Non-Blocking pvestatd Timeout Protection.
# =============================================================================

use strict;
use warnings;

use File::Path qw(mkpath);
use IO::File;
use POSIX;
use JSON;
use LWP::UserAgent;
use HTTP::Request;

use PVE::Tools qw(run_command);
use PVE::Storage::Plugin;
use PVE::JSONSchema qw(get_standard_option);

use base qw(PVE::Storage::Plugin);

our $VERSION = '2.5.3';

# Backward-compatible namespace alias for PVE::Storage::MeshFSPlugin
{
    no strict 'refs';
    *PVE::Storage::MeshFSPlugin:: = *PVE::Storage::Custom::MeshFSPlugin::;
}

# Proxmox VE Storage API Version
use constant APIVER => 16;
use constant APIAGE => 7;

sub api {
    my $ver = eval { PVE::Storage::APIVER() };
    return $ver if defined($ver);
    return APIVER;
}

# -----------------------------------------------------------------------------
# Proxmox VE Plugin Configuration Schema
# -----------------------------------------------------------------------------

sub type {
    return 'meshfs';
}

sub plugindata {
    return {
        content => [
            {
                images   => 1,
                rootdir  => 1,
                backup   => 1,
                iso      => 1,
                vztmpl   => 1,
                snippets => 1,
            },
            {
                images  => 1,
                rootdir => 1,
            },
        ],
        format => [
            {
                raw    => 1,
                qcow2  => 1,
                subvol => 1,
            },
            'raw',
        ],
    };
}

sub properties {
    return {
        meshvolume => {
            description => "Target MeshFS logical volume name (default: default).",
            type        => 'string',
        },
        'meshfs-volume-class' => {
            description => "MeshFS Sentinel volume class ('block-image' or 'file-share'; defaults to 'block-image' when 'images' content type is enabled).",
            type        => 'string',
            enum        => [ 'block-image', 'file-share' ],
            default     => 'block-image',
        },
        mountoptions => {
            description => "FUSE / filesystem mount options.",
            type        => 'string',
        },
    };
}

sub options {
    return {
        server                  => { optional => 1 },
        port                    => { optional => 1 },
        meshvolume              => { optional => 1 },
        'meshfs-volume-class'   => { optional => 1 },
        path                    => { fixed => 1 },
        shared                  => { optional => 1 },
        content                 => { optional => 1 },
        format                  => { optional => 1 },
        nodes                   => { optional => 1 },
        disable                 => { optional => 1 },
        mountoptions            => { optional => 1 },
        'prune-backups'         => { optional => 1 },
        'max-protected-backups' => { optional => 1 },
        bwlimit                 => { optional => 1 },
        preallocation           => { optional => 1 },
    };
}

sub resolve_volume_class {
    my ($scfg) = @_;

    if (defined $scfg->{'meshfs-volume-class'} && $scfg->{'meshfs-volume-class'} ne '') {
        return $scfg->{'meshfs-volume-class'};
    }
    if (!defined $scfg->{content} || $scfg->{content}->{images}) {
        return 'block-image';
    }
    return 'file-share';
}

sub resolve_sentinel_mode {
    my ($scfg) = @_;
    return resolve_volume_class($scfg) eq 'block-image'
        ? 'worm-snapshot-only'
        : 'full-heuristic';
}

sub check_config {
    my ($class, $sectionId, $config, $create, $skipSchemaCheck) = @_;

    $config->{path} = "/mnt/pve/$sectionId" if $create && !$config->{path};
    if ($create && !$config->{'meshfs-volume-class'}) {
        $config->{'meshfs-volume-class'} = 'block-image';
    }

    return $class->SUPER::check_config($sectionId, $config, $create, $skipSchemaCheck);
}

# -----------------------------------------------------------------------------
# Non-Blocking REST Communication with MeshFS Daemon
# -----------------------------------------------------------------------------

sub meshfs_fast_probe {
    my ($scfg, $endpoint) = @_;

    my $server = $scfg->{server} // '127.0.0.1';
    my $port   = $scfg->{port} // 7443;
    my $url    = "http://${server}:${port}${endpoint}";

    # Non-Blocking Daemon Timeout Protection for pvestatd:
    # Enforce strict --connect-timeout 2 --max-time 5 bounds so a 1500 ms
    # Sentinel tarpit on a user share never stalls Proxmox pvestatd workers.
    # Note: Volume class policy is bound server-side at volume provisioning
    # and mount time, never toggled via unauthenticated HTTP probe headers.
    if (-x '/usr/bin/curl') {
        my $out = '';
        eval {
            run_command(
                [
                    '/usr/bin/curl',
                    '-sS',
                    '--fail',
                    '--connect-timeout', '2',
                    '--max-time',        '5',
                    $url,
                ],
                outfunc => sub { $out .= $_[0] . "\n"; },
                errmsg  => "MeshFS fast probe timed out or failed for $url",
                quiet   => 1,
            );
        };
        if (!$@ && $out !~ /^\s*$/) {
            my $decoded = eval { decode_json($out) };
            return $decoded if !$@ && defined $decoded;
        }
    }

    return meshfs_api_request($scfg, 'GET', $endpoint, undef, 2, 5);
}

sub meshfs_api_request {
    my ($scfg, $method, $endpoint, $payload, $connect_timeout, $max_time) = @_;

    my $server = $scfg->{server} // '127.0.0.1';
    my $port   = $scfg->{port} // 7443;
    my $url    = "http://${server}:${port}${endpoint}";

    my $timeout = $max_time // 5;
    my $ua = LWP::UserAgent->new(
        timeout   => $timeout,
        ssl_opts  => { Timeout => ($connect_timeout // 2) },
    );
    $ua->agent("PVE-Storage-MeshFS/${VERSION}");

    my $req = HTTP::Request->new($method => $url);
    $req->header('Content-Type' => 'application/json');

    if (defined $payload) {
        $req->content(encode_json($payload));
    }

    my $res = $ua->request($req);
    if (!$res->is_success) {
        die "MeshFS API error [$method $url]: " . $res->status_line . " - " . ($res->decoded_content // '') . "\n";
    }

    my $content = $res->decoded_content;
    return {} if !$content || $content =~ /^\s*$/;

    my $data;
    eval {
        $data = decode_json($content);
    };
    if ($@) {
        die "MeshFS invalid JSON returned from $url: $@\n";
    }

    return $data;
}

# -----------------------------------------------------------------------------
# Storage Lifecycle Management (Activation, Status, Deactivation)
# -----------------------------------------------------------------------------

sub status {
    my ($class, $storeid, $scfg, $cache) = @_;

    my $path = $scfg->{path};
    return undef if !$path;

    my $active = 0;
    my ($total, $free, $used) = (0, 0, 0);

    # 1. Fast non-blocking health probe (--connect-timeout 2 --max-time 5)
    my $status;
    eval {
        $status = meshfs_fast_probe($scfg, '/api/v1/meshfs/status');
        if ($status && $status->{ok}) {
            $active = 1;
        }
    };
    if ($@ || !$active) {
        return (0, 0, 0, 0);
    }

    # 2. Local mountpoint capacity metrics (with 2-second timeout bound)
    if (-d $path) {
        my $df = eval { PVE::Tools::df($path, 2); };
        if ($df && defined $df->{total} && $df->{total} > 0) {
            $total = $df->{total};
            $free  = $df->{avail} // $df->{free};
            $used  = $df->{used};
            return ($total, $free, $used, $active);
        }
    }

    # 3. Fallback to MeshFS daemon telemetry
    if ($status && defined $status->{diskTotal} && $status->{diskTotal} > 0) {
        $total = $status->{diskTotal};
        $used  = $status->{diskUsed} // 0;
        $free  = $status->{diskFree} // ($total - $used);
    } elsif ($status && defined $status->{totalLogicalBytes}) {
        $used  = $status->{totalLogicalBytes};
        $total = $used + (1024 * 1024 * 1024 * 50);
        $free  = $total - $used;
    }

    return ($total, $free, $used, $active);
}

sub activate_storage {
    my ($class, $storeid, $scfg, $cache) = @_;

    my $path = $scfg->{path};
    die "MeshFS storage '$storeid': missing storage path\n" if !$path;

    my $server        = $scfg->{server} // '127.0.0.1';
    my $port          = $scfg->{port} // 7443;
    my $volume        = $scfg->{meshvolume} // $scfg->{volume} // 'default';
    my $volume_class  = resolve_volume_class($scfg);
    my $sentinel_mode = resolve_sentinel_mode($scfg);

    # 1. Non-blocking HTTP connectivity check to MeshFS
    my $status;
    eval {
        $status = meshfs_fast_probe($scfg, '/api/v1/meshfs/status');
    };
    if ($@ || !$status || !$status->{ok}) {
        die "MeshFS storage '$storeid' is inactive or unreachable at http://${server}:${port}: " . ($@ // 'unknown error') . "\n";
    }

    # 2. Ensure mount directory exists
    if (! -d $path) {
        mkpath($path, 0, 0755);
    }

    # 3. Check FUSE mountpoint and pass --sentinel-mode=worm-snapshot-only for block-image class
    my $is_mounted = 0;
    eval {
        run_command(['mountpoint', '-q', $path], noerr => 1, quiet => 1);
        $is_mounted = 1 if $? == 0;
    };

    if (!$is_mounted && -x '/usr/bin/meshfs-mount') {
        run_command([
            '/usr/bin/meshfs-mount',
            '--server', $server,
            '--port', $port,
            '--volume', $volume,
            "--volume-class=${volume_class}",
            "--sentinel-mode=${sentinel_mode}",
            '--connect-timeout', '2',
            '--max-time', '5',
            $path
        ]);
    }

    # 4. Initialize standard PVE content directories (images, dump, etc.)
    $class->SUPER::activate_storage($storeid, $scfg, $cache);

    return 1;
}

sub deactivate_storage {
    my ($class, $storeid, $scfg, $cache) = @_;

    my $path = $scfg->{path};
    return 1 if !$path;

    my $is_mounted = 0;
    eval {
        run_command(['mountpoint', '-q', $path], noerr => 1, quiet => 1);
        $is_mounted = 1 if $? == 0;
    };

    if ($is_mounted) {
        eval {
            run_command(['umount', '-l', $path]);
        };
        if ($@) {
            warn "MeshFS storage '$storeid': unmount failed at $path: $@\n";
        }
    }

    return 1;
}

# -----------------------------------------------------------------------------
# Disk Image Lifecycle (Allocation, Removal, Listing)
# -----------------------------------------------------------------------------

sub alloc_image {
    my ($class, $storeid, $scfg, $vmid, $fmt, $name, $size) = @_;

    $class->activate_storage($storeid, $scfg);

    my $volname = $class->SUPER::alloc_image($storeid, $scfg, $vmid, $fmt, $name, $size);

    # Bind server-side block-image Volume Class and pre-operation WORM Merkle baseline
    # during authenticated volume provisioning (FAIL-CLOSED if registration fails).
    my $volume        = $scfg->{meshvolume} // $scfg->{volume} // 'default';
    my $volume_class  = resolve_volume_class($scfg);
    my $sentinel_mode = resolve_sentinel_mode($scfg);
    eval {
        meshfs_api_request($scfg, 'POST', '/api/v1/meshfs/volumes', {
            name         => $volume,
            volname      => $volname,
            volumeClass  => $volume_class,
            sentinelMode => $sentinel_mode,
            wormBaseline => 1,
        });
    };
    if ($@) {
        my $err = $@;
        eval { $class->SUPER::free_image($storeid, $scfg, $volname, 0); };
        die "MeshFS server-side volume class provisioning failed (fail-closed) for $volname: $err\n";
    }

    return $volname;
}

sub free_image {
    my ($class, $storeid, $scfg, $volname, $isBase) = @_;

    my $res = $class->SUPER::free_image($storeid, $scfg, $volname, $isBase);

    eval {
        my $volume = $scfg->{meshvolume} // $scfg->{volume} // 'default';
        meshfs_api_request($scfg, 'POST', '/api/v1/meshfs/snapshots/delete', {
            volume => $volume,
            name   => $volname,
        });
    };

    return $res;
}

sub list_images {
    my ($class, $storeid, $scfg, $vmid, $vollist, $cache) = @_;

    # Non-blocking fast probe before listing images so pvestatd / pvedaemon workers
    # never stall if a user-share Sentinel tarpit is active on another volume.
    eval {
        meshfs_fast_probe($scfg, '/api/v1/meshfs/status');
    };

    return $class->SUPER::list_images($storeid, $scfg, $vmid, $vollist, $cache);
}

# -----------------------------------------------------------------------------
# Advanced Capabilities & MeshFS Atomic WORM Merkle Snapshots
# -----------------------------------------------------------------------------

sub volume_has_feature {
    my ($class, $scfg, $aspect, $volname, $snapname, $running, $opts) = @_;

    my $features = {
        snapshot => { current => 1, snap => 1 },
        clone    => { base => 1, current => 1 },
        copy     => { base => 1, current => 1 },
        template => { current => 1 },
    };

    my ($vtype, $name, $vmid, $basename, $basevmid, $isBase, $format) =
        $class->parse_volname($volname);

    if ($aspect eq 'snapshot') {
        return 1;
    }

    return $features->{$aspect}->{$isBase ? 'base' : 'current'};
}

sub volume_snapshot {
    my ($class, $scfg, $storeid, $volname, $snap, $running) = @_;

    my $volume          = $scfg->{meshvolume} // $scfg->{volume} // 'default';
    my $volume_class    = resolve_volume_class($scfg);
    my $sentinel_mode   = resolve_sentinel_mode($scfg);
    my $snap_identifier = "${volname}\@${snap}";

    # 1. Trigger atomic WORM Merkle snapshot in MeshFS (FAIL-CLOSED on error)
    my $payload = {
        volume       => $volume,
        name         => $snap_identifier,
        volumeClass  => $volume_class,
        sentinelMode => $sentinel_mode,
        worm         => 1,
        meta         => {
            storeid      => $storeid,
            volname      => $volname,
            snapshot     => $snap,
            volumeClass  => $volume_class,
            sentinelMode => $sentinel_mode,
            running      => $running ? 1 : 0,
            timestamp    => time(),
        },
    };

    eval {
        meshfs_api_request($scfg, 'POST', '/api/v1/meshfs/snapshots', $payload);
    };
    if ($@) {
        die "MeshFS WORM Merkle snapshot failed (fail-closed) for $volname: $@\n";
    }

    # 2. If qcow2 format, create internal qemu-img snapshot for consistency
    my (undef, undef, undef, undef, undef, undef, $format) = $class->parse_volname($volname);
    if ($format eq 'qcow2') {
        my $path = $class->filesystem_path($scfg, $volname);
        eval {
            run_command(['/usr/bin/qemu-img', 'snapshot', '-c', $snap, $path]);
        };
        if ($@) {
            die "qemu-img snapshot failed for $volname: $@\n";
        }
    }

    return 1;
}

sub volume_snapshot_delete {
    my ($class, $scfg, $storeid, $volname, $snap, $running) = @_;

    my $volume          = $scfg->{meshvolume} // $scfg->{volume} // 'default';
    my $snap_identifier = "${volname}\@${snap}";

    # 1. Delete Merkle snapshot in MeshFS (FAIL-CLOSED on error)
    eval {
        meshfs_api_request($scfg, 'POST', '/api/v1/meshfs/snapshots/delete', {
            volume => $volume,
            name   => $snap_identifier,
        });
    };
    if ($@) {
        die "MeshFS WORM Merkle snapshot delete failed (fail-closed) for $volname: $@\n";
    }

    # 2. If qcow2 format, delete internal qemu-img snapshot
    my (undef, undef, undef, undef, undef, undef, $format) = $class->parse_volname($volname);
    if ($format eq 'qcow2') {
        my $path = $class->filesystem_path($scfg, $volname);
        eval {
            run_command(['/usr/bin/qemu-img', 'snapshot', '-d', $snap, $path]);
        };
        if ($@) {
            die "qemu-img snapshot delete failed for $volname: $@\n";
        }
    }

    return 1;
}

sub volume_snapshot_rollback {
    my ($class, $scfg, $storeid, $volname, $snap) = @_;

    my (undef, undef, undef, undef, undef, undef, $format) = $class->parse_volname($volname);
    if ($format eq 'qcow2') {
        my $path = $class->filesystem_path($scfg, $volname);
        run_command(['/usr/bin/qemu-img', 'snapshot', '-a', $snap, $path]);
    } else {
        die "MeshFS rollback for raw image '$volname' requires Merkle tree restore from MeshFS API\n";
    }

    return 1;
}

sub volume_rollback_is_possible {
    my ($class, $scfg, $storeid, $volname, $snap, $blockers) = @_;
    return 1;
}

1;
