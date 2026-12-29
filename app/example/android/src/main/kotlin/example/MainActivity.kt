package example

import android.app.Activity
import android.app.AlertDialog
import android.app.Application
import android.os.Bundle
import android.os.Looper
import android.os.SystemClock
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.util.concurrent.FutureTask
import kotlin.concurrent.thread
import sayso.Report
import sayso.Reporting
import sayso.SaySo
import sayso.Submitted
import sayso.startSaySo
import uniffi.example_library.crash

class ExampleApp : Application() {
    private val starting = FutureTask { startSaySo(this, server = BuildConfig.SERVER, name = "example") }

    /** Waits until it has started, so not on the main thread before the first picture. */
    val saySo: SaySo get() = starting.get()

    override fun onCreate() {
        super.onCreate()
        Thread(starting).start()
    }
}

/** Shows when to ask what. The looks are Android's own from long ago, to need no library. */
class MainActivity : Activity() {
    private val saySo get() = (application as ExampleApp).saySo
    private val crashes get() = getSharedPreferences("crashes", MODE_PRIVATE)
    private lateinit var page: LinearLayout
    private lateinit var countQuestion: LinearLayout

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        page = column()
        setContentView(ScrollView(this).apply {
            fitsSystemWindows = true
            addView(page)
        })
        countQuestion = page.section("May we count that you use this app?") {
            text("Once a day the app would tell us that it was used, its version, your system, and roughly how often each feature was used. No name, no ID, nothing about your files. We only keep totals. You can change this in Settings.")
            button("Don't count") { answerCount(false) }
            button("Count") { answerCount(true) }
        }
        page.section("The app") {
            for (feature in listOf("scan", "export")) button("Use $feature") {
                saySo.used(feature)
                saySo.finishedATask()
                showCountQuestion()
            }
        }
        page.section("Settings") {
            button("What is counted") { tell("Sent once a day", saySo.exampleCount()) }
            button("Counting on or off") { tellIfLost(saySo.setCounts(saySo.counts() != true)); tell("Counting", "${saySo.counts()}") }
            for (choice in Reporting.entries) button("Reports: $choice") { tellIfLost(saySo.setReporting(choice)) }
            button("Report a problem") { askForProblem() }
        }
        page.section("Crash") {
            for (how in listOf("panic", "fault", "nowhere", "abort", "overflow")) button(how) { crash(how) }
            button("exception") { opens("/a/private/name.pdf") }
            button("hang") { SystemClock.sleep(60_000) }
            button("At every start") { crashes.edit().putBoolean("at every start", true).commit(); crash("panic") }
        }
        countQuestion.visibility = LinearLayout.GONE
        // Once there is nothing else to do, which is after the first picture
        Looper.myQueue().addIdleHandler {
            thread {
                // Before anything else of the app loads, in case it is that which crashes
                val asksFirst = saySo.shouldAskFirst()
                if (!asksFirst && crashes.getBoolean("at every start", false)) crash("panic")
                val report = saySo.crashToAskAbout()
                runOnUiThread {
                    showCountQuestion()
                    if (report != null) showReport("The app stopped unexpectedly last time", report, isCrash = true)
                }
            }
            false
        }
    }

    override fun onStart() {
        super.onStart()
        thread { saySo.cameToFront() }
    }

    private fun opens(name: String): Nothing = try {
        error("cannot open $name")
    } catch (cause: IllegalStateException) {
        throw UnsupportedOperationException("while opening $name", cause)
    }

    private fun tellIfLost(isKept: Boolean) {
        if (!isKept) tell("That couldn't be saved", "Is the storage full?")
    }

    private fun showCountQuestion() {
        countQuestion.visibility = if (saySo.shouldAskToCount()) LinearLayout.VISIBLE else LinearLayout.GONE
    }

    private fun answerCount(yes: Boolean) {
        tellIfLost(saySo.setCounts(yes))
        showCountQuestion()
    }

    /** Shows all that would be sent. */
    private fun showReport(title: String, report: Report, isCrash: Boolean, written: String = "") {
        val note = EditText(this).apply { hint = "Add a sentence, if you like"; setText(written) }
        val always = CheckBox(this).apply { text = "Always send reports from now on" }
        AlertDialog.Builder(this)
            .setTitle(title)
            .setView(ScrollView(this).apply {
                addView(column().apply {
                    if (isCrash) {
                        addView(note)
                        addView(always)
                    }
                    text(report.text)
                })
            })
            .setNegativeButton("Don't send") { _, _ -> saySo.discardReport(report.id) }
            .setPositiveButton("Send") { _, _ ->
                when (saySo.submitReport(report.id, note.text.toString())) {
                    Submitted.ACCEPTED -> tell("Thanks", "It's on its way. To have it deleted, write to privacy@example.org and name this number:\n${report.id}")
                    Submitted.GONE -> tell("Not sent", "This was already answered in another window.")
                    Submitted.NOT_SAVED -> {
                        showReport("That couldn't be saved. Is the storage full?", report, isCrash, note.text.toString())
                        return@setPositiveButton
                    }
                }
                if (always.isChecked) tellIfLost(saySo.setReporting(Reporting.ALWAYS))
            }
            .show()
    }

    private fun askForProblem() {
        val note = EditText(this).apply { hint = "What went wrong?" }
        AlertDialog.Builder(this)
            .setTitle("Report a problem")
            .setMessage("We can't reply, because we don't know who you are.")
            .setView(note)
            .setPositiveButton("Next") { _, _ ->
                saySo.describeProblem(note.text.toString())?.let { showReport("This would be sent", it, isCrash = false) }
            }
            .show()
    }

    private fun tell(title: String, text: String) {
        AlertDialog.Builder(this).setTitle(title).setMessage(text).setPositiveButton("OK", null).show()
    }

    private fun column() = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(40, 20, 40, 20)
    }

    private fun LinearLayout.section(title: String, fill: LinearLayout.() -> Unit) = column().also {
        it.text(title)
        it.fill()
        addView(it)
    }

    private fun LinearLayout.text(text: String) = addView(TextView(context).also { it.text = text })

    private fun LinearLayout.button(name: String, onClick: () -> Unit) = addView(Button(context).also {
        it.text = name
        it.isAllCaps = false
        it.setOnClickListener { onClick() }
    })
}
