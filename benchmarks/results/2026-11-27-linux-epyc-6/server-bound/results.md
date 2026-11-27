# EPYC-Rome server-bound benchmark

This run compares the transport and body changes with the original framework at `4bf1012`. The compact request-head and JSON scratch experiment is measured separately.

HTTP/1.1 release builds from the same benchmark lockfile, with two workers pinned to vCPUs 8–9 and six load-generator threads pinned to vCPUs 10–15. Three randomized server-order repetitions, 96 keep-alive connections, one second of warm-up and three seconds measured per route. The shared VM produced substantial run-to-run variation.

The original binary is used for `steelwake-before` and `steelwake-tpc-before`. Other names follow the repository benchmark runner. The runner used a dedicated loopback port. All 126 samples reported zero load-generator errors and only the expected HTTP status.

## plaintext

| Server | Median req/s | Min–max req/s | Median p50 (µs) | Median p95 (µs) | Median p99 (µs) | Median peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| steelwake-before | 143,419 | 134,512–155,626 | 649 | 1,032 | 1,209 | 5.3 |
| steelwake | 146,635 | 143,653–166,677 | 638 | 990 | 1,171 | 5.3 |
| hyper | 157,331 | 143,081–166,000 | 592 | 937 | 1,124 | 4.5 |
| axum | 150,083 | 114,377–152,520 | 620 | 982 | 1,229 | 5.8 |
| steelwake-tpc-before | 167,144 | 165,426–185,268 | 545 | 750 | 839 | 5.4 |
| steelwake-tpc | 168,658 | 167,268–177,282 | 546 | 765 | 864 | 5.3 |
| hyper-tpc | 174,919 | 170,246–175,933 | 526 | 735 | 847 | 4.0 |

## json

| Server | Median req/s | Min–max req/s | Median p50 (µs) | Median p95 (µs) | Median p99 (µs) | Median peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| steelwake-before | 164,441 | 151,968–168,289 | 570 | 888 | 1,063 | 5.5 |
| steelwake | 149,721 | 146,211–160,016 | 620 | 994 | 1,163 | 5.5 |
| hyper | 142,405 | 140,331–153,536 | 651 | 1,048 | 1,256 | 4.9 |
| axum | 118,827 | 118,640–148,167 | 785 | 1,244 | 1,490 | 6.4 |
| steelwake-tpc-before | 163,934 | 163,156–171,744 | 563 | 778 | 883 | 5.4 |
| steelwake-tpc | 157,102 | 151,448–160,950 | 593 | 826 | 1,080 | 5.3 |
| hyper-tpc | 171,907 | 171,746–173,719 | 537 | 745 | 863 | 4.4 |

## path_query

| Server | Median req/s | Min–max req/s | Median p50 (µs) | Median p95 (µs) | Median p99 (µs) | Median peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| steelwake-before | 141,081 | 136,707–141,299 | 664 | 1,029 | 1,212 | 5.7 |
| steelwake | 145,698 | 140,542–159,947 | 640 | 1,017 | 1,198 | 5.5 |
| hyper | 137,546 | 136,898–138,577 | 678 | 1,054 | 1,235 | 5.0 |
| axum | 113,140 | 110,794–113,475 | 826 | 1,312 | 1,541 | 6.9 |
| steelwake-tpc-before | 160,139 | 159,529–168,438 | 580 | 792 | 915 | 5.4 |
| steelwake-tpc | 160,138 | 159,950–164,036 | 579 | 787 | 906 | 5.3 |
| hyper-tpc | 173,453 | 161,873–178,087 | 530 | 744 | 852 | 4.6 |

## post_valid

| Server | Median req/s | Min–max req/s | Median p50 (µs) | Median p95 (µs) | Median p99 (µs) | Median peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| steelwake-before | 137,802 | 130,989–159,738 | 677 | 1,074 | 1,279 | 5.7 |
| steelwake | 156,631 | 138,910–160,234 | 597 | 933 | 1,106 | 5.6 |
| hyper | 124,930 | 119,669–126,531 | 764 | 1,200 | 1,461 | 5.2 |
| axum | 112,982 | 108,637–131,619 | 870 | 1,325 | 1,564 | 7.0 |
| steelwake-tpc-before | 159,096 | 155,581–159,591 | 577 | 822 | 942 | 5.4 |
| steelwake-tpc | 161,184 | 161,031–163,374 | 572 | 789 | 882 | 5.3 |
| hyper-tpc | 141,558 | 138,673–144,026 | 560 | 1,281 | 1,534 | 4.6 |

## post_invalid

| Server | Median req/s | Min–max req/s | Median p50 (µs) | Median p95 (µs) | Median p99 (µs) | Median peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| steelwake-before | 131,066 | 130,676–134,296 | 711 | 1,121 | 1,332 | 5.7 |
| steelwake | 130,311 | 75,642–131,648 | 718 | 1,120 | 1,359 | 5.6 |
| hyper | 166,092 | 141,032–166,538 | 576 | 899 | 1,078 | 5.2 |
| axum | 121,018 | 120,878–138,507 | 779 | 1,268 | 1,505 | 7.2 |
| steelwake-tpc-before | 149,043 | 147,346–153,103 | 604 | 900 | 1,018 | 5.4 |
| steelwake-tpc | 158,612 | 156,606–159,946 | 589 | 817 | 916 | 5.4 |
| hyper-tpc | 161,446 | 158,197–170,417 | 501 | 1,100 | 1,256 | 4.7 |

## not_found

| Server | Median req/s | Min–max req/s | Median p50 (µs) | Median p95 (µs) | Median p99 (µs) | Median peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| steelwake-before | 140,970 | 140,867–158,669 | 662 | 1,037 | 1,219 | 5.9 |
| steelwake | 144,865 | 144,413–162,329 | 647 | 1,001 | 1,168 | 5.6 |
| hyper | 168,052 | 141,764–174,538 | 554 | 894 | 1,063 | 5.2 |
| axum | 144,198 | 133,003–160,333 | 646 | 1,032 | 1,256 | 7.3 |
| steelwake-tpc-before | 168,636 | 160,549–171,872 | 550 | 754 | 857 | 5.4 |
| steelwake-tpc | 155,361 | 155,330–158,823 | 597 | 810 | 963 | 5.4 |
| hyper-tpc | 181,294 | 171,575–187,484 | 506 | 726 | 835 | 4.7 |
