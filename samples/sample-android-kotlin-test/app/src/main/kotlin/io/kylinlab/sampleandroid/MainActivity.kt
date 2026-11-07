package io.kylinlab.sampleandroid

import android.app.Activity
import android.graphics.Typeface
import android.os.Bundle
import android.widget.ScrollView
import android.widget.TextView

/**
 * Runs the mobile subset on start and shows the result. The report file path is
 * printed too, so `adb pull` can collect it for `report.py` without any UI
 * plumbing.
 */
class MainActivity : Activity() {
    private lateinit var output: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        output = TextView(this).apply {
            setPadding(48, 48, 48, 48)
            typeface = Typeface.MONOSPACE
            textSize = 14f
        }
        setContentView(ScrollView(this).apply { addView(output) })
        output.text = "running the KylinDriver mobile subset..."

        Thread {
            val result = runCatching { AndroidE2ERunner.run(this) }
            runOnUiThread {
                output.text = result.fold(
                    onSuccess = { (summary, _) -> summary },
                    onFailure = { failure -> "sample android kotlin failed: $failure" },
                )
            }
        }.start()
    }
}
