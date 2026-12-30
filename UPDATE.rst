EVA ICS 4.3.0
*************

What is new
===========

* Run ``eva doctor`` to diagnose a local node without changing it.
* Use ``--test`` on supported deploy commands to validate parameters without
  applying changes, or ``--wait`` on service deploy and restart to wait for readiness.
* ``eva update --dry-run`` downloads and verifies an update without installing it.
  ``eva update --test`` still installs a test build.

Update instructions
===================

Back up your node first. If you use custom Tera templates, test them with
Tera 2 before upgrading production nodes.

For EVA ICS versions earlier than 4.3, specify the new repository explicitly::

    EVA_REPOSITORY_URL=https://pub.velor.is
    # If eva-shell is older than 0.2.50, upgrade it first:
    eva venv update eva-shell
    eva update --repository-url "$EVA_REPOSITORY_URL/eva4"

    # Or directly, including with older versions of eva-shell:
    /opt/eva4/bin/eva-cloud-manager node update --repository-url "$EVA_REPOSITORY_URL/eva4"
