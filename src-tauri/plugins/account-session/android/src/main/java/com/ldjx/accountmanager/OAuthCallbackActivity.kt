package com.ldjx.accountmanager

import android.app.Activity
import android.content.Intent
import android.os.Bundle

class OAuthCallbackActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        handleCallbackIntent(intent)
    }

    override fun onNewIntent(intent: Intent?) {
        super.onNewIntent(intent)
        handleCallbackIntent(intent)
    }

    private fun handleCallbackIntent(intent: Intent?) {
        runCatching {
            val callbackUrl = intent?.dataString?.trim().orEmpty()
            if (callbackUrl.isNotEmpty()) {
                AccountSessionCoordinator.emitOAuthCallback(applicationContext, callbackUrl)
            }
            packageManager.getLaunchIntentForPackage(packageName)?.apply {
                addFlags(
                    Intent.FLAG_ACTIVITY_CLEAR_TOP or
                        Intent.FLAG_ACTIVITY_SINGLE_TOP or
                        Intent.FLAG_ACTIVITY_NEW_TASK,
                )
                startActivity(this)
            }
        }
        finish()
    }
}
