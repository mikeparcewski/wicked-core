category: fixed
When worker admission is pending, for example because of a quota or insufficient memory, Core pauses if run confirmations are on or the step calls for a human decision after it runs. The pause shows the cluster’s reason when available. Retry the same helper or stop the run. Without either requirement, Core can still try another eligible helper.
