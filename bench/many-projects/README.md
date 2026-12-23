# One server, many projects

`run.py` measures what a workspace of many projects costs on PostgreSQL: the
peak memory of the server and of the process that links imports, and the time
of a one-file change. It uses only the Python standard library and needs Linux
(it reads `/proc`) and `psql`.

`generate.py` writes the projects: 45 Python packages by default, sized for
about 730,000 graph nodes in all. `lib00` is imported by ten of them.

| Stage | What runs |
| --- | --- |
| `fill` | `sync --no-graph` of every project, so that every graph is still to be built |
| `serve_alone` | `serve` as it runs by default, until every `project` and `link` job is done |
| `first_link` | One `link` job from nothing, in `worker --once` |
| `comment` | A comment added to `lib00`: its sync, its `project` job and the `link` job, each a process of its own |
| `export` | A function added to `lib00`, the same way |
| `leaf` | A comment added to a project no other imports |
| `second_sync` | `sync` of another project three seconds into a link from nothing |
| `serve_and_worker` | A second store, with `serve --jobs no-graph` and `graphicle worker` side by side (a program without that option skips it) |

```sh
python3 bench/many-projects/run.py --bin target/release/graphicle \
  --work /tmp/many --out /tmp/many-out --label after \
  --database-url "host=/var/run/postgresql dbname=graphicle user=graphicle"
```

The four stages after `serve_alone` run `--repeats` times each (3 by default);
the others run once. With `--own-names-only` the pages name no function of
another project, which leaves the search for such names out of the measured
`link` jobs.

`<out>/<label>.json` holds every number, written after each stage. Memory is
the peak resident set the kernel recorded: `VmHWM` for the server and the
worker, `ru_maxrss` for a process that ran to its end. The logs beside it have
the program's own phase timings and every write lock held for two seconds or
more.
