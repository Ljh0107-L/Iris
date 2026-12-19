Start one shell command. Run it as a background task with `{wait}=0`. Iris tracks the process and captures its output. Run the program directly so its exit status and log stay attached to the command ID.

Choose the settings that fit the request:

- A quick check you need for your next step: use `kind="job"` and give it time to finish in this call. Each call starts in `workdir` or the session directory. Keep dependent shell setup and execution together.
- A long build with other work to do: use `kind="job"`, `{wait}=0`. Set `check_in_ms` to the interval at which a fresh look at progress would help. Iris spaces out reminders when output stays quiet. For exit only, set `check_in_ms=0` and `wake_on=[]`.
- A dev server: use `kind="service"`, `{wait}=0` and `wake_on` with a distinctive startup string from that server. For example, `wake_on=["Listening on", "Local:"]` matches the first line containing either literal. Check the initial output too. Once the URL is available, exercise the requested route. If the user wants to try it, leave it running and share the URL. If you started it solely for verification, use `stop_command` with its ID when your checks finish.
- A program that will need a response: set `interactive=true` when starting it. Send input later with `{read}`. Use noninteractive options for unattended jobs.

The wait controls when this call returns. A running command continues through timeouts, new messages and turn interruptions. Keep its ID and log path. For large output, set `max_output_tokens` and inspect the relevant part of the log when you need more detail. Iris delivers exit status and the last output when a background command ends.
